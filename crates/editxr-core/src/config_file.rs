//! Configuration file text to [`ConfigLayer`] (F-032, #422, ADR-390-003).
//!
//! A pure, bounded parser for the TOML subset the config schema uses, so no new
//! external dependency is needed (a TOML crate would require its own
//! dependency-review record). It does no IO: the adapter in `editxr-app` finds
//! and reads the files, then hands the text here.
//!
//! Accepted grammar (anything else is a [`ConfigError::InvalidField`]):
//! - blank lines and `#` comments (whole line or after a value)
//! - `key = value` where value is a bare integer, `true`/`false`, or a
//!   double-quoted string without escapes
//! - one `[keybindings]` table of `"chord" = "action"` pairs
//!
//! Keys: `theme`, `tab_width`, `soft_wrap` (`true` or `false`), `autosave_interval_secs`, `a2a_network_listener`,
//! `allow_insecure_remote_agents`, `agent_binding` (`"local"` or
//! `"remote:<addr>"`). Unknown keys are rejected, never silently ignored.
//!
//! Network A2A does not exist in this build (A2A runs on the local socket), so
//! `a2a_network_listener = true`, `allow_insecure_remote_agents = true` and any
//! `agent_binding = "remote:<addr>"` are refused at load with
//! [`NETWORK_A2A_UNAVAILABLE`]; `false` and `"local"` stay accepted so that
//! `migrate-config` output loads.

use crate::config::{AgentNetworkBinding, ConfigError, ConfigLayer, Theme};

/// Largest config text accepted (INV-011).
pub const MAX_CONFIG_BYTES: usize = 1024 * 1024;
/// Most lines accepted (INV-011).
pub const MAX_CONFIG_LINES: usize = 4096;
/// Most keybinding entries accepted in one layer (INV-011).
pub const MAX_CONFIG_KEYBINDINGS: usize = 256;

fn invalid(field: &str, details: impl Into<String>) -> ConfigError {
    ConfigError::InvalidField {
        field: field.to_string(),
        details: details.into(),
    }
}

fn strip_comment(line: &str) -> &str {
    let mut in_string = false;
    for (index, ch) in line.char_indices() {
        match ch {
            '"' => in_string = !in_string,
            '#' if !in_string => return &line[..index],
            _ => {}
        }
    }
    line
}

enum SplitError {
    MissingEquals,
    UnclosedQuote(usize),
}

fn split_assignment(line: &str) -> Result<(&str, &str), SplitError> {
    let mut open_quote_col = None;
    for (char_idx, (byte_idx, ch)) in line.char_indices().enumerate() {
        match ch {
            '"' if open_quote_col.is_some() => open_quote_col = None,
            '"' => open_quote_col = Some(char_idx + 1),
            '=' if open_quote_col.is_none() => {
                return Ok((&line[..byte_idx], &line[byte_idx + 1..]));
            }
            _ => {}
        }
    }
    match open_quote_col {
        Some(col) => Err(SplitError::UnclosedQuote(col)),
        None => Err(SplitError::MissingEquals),
    }
}

fn parse_string(field: &str, raw: &str) -> Result<String, ConfigError> {
    let inner = raw
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .filter(|inner| !inner.contains('"') && !inner.contains('\\'))
        .ok_or_else(|| invalid(field, "expected a double-quoted string without escapes"))?;
    if inner
        .bytes()
        .any(|byte| matches!(byte, 0..=8 | 10..=31 | 127))
    {
        return Err(invalid(
            field,
            "string contains a forbidden raw control byte",
        ));
    }
    Ok(inner.to_string())
}

fn parse_bool(field: &str, raw: &str) -> Result<bool, ConfigError> {
    match raw {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(invalid(field, "expected true or false")),
    }
}

/// Message for every network-A2A setting this build refuses (E19: no silent no-ops).
pub const NETWORK_A2A_UNAVAILABLE: &str =
    "network A2A is not available in this build; A2A runs on the local socket";

/// A boolean whose `true` would enable network A2A: `false` stays accepted (migrate-config writes it), `true` is refused.
fn parse_local_only_bool(field: &str, raw: &str) -> Result<bool, ConfigError> {
    if parse_bool(field, raw)? {
        return Err(invalid(field, NETWORK_A2A_UNAVAILABLE));
    }
    Ok(false)
}

fn parse_uint<T: std::str::FromStr>(field: &str, raw: &str) -> Result<T, ConfigError> {
    raw.parse::<T>()
        .map_err(|_| invalid(field, "expected a non-negative integer in range"))
}

fn parse_binding(field: &str, raw: &str) -> Result<AgentNetworkBinding, ConfigError> {
    let spec = parse_string(field, raw)?;
    if spec == "local" {
        return Ok(AgentNetworkBinding::LocalLoopback);
    }
    match spec.strip_prefix("remote:") {
        Some(addr) if !addr.is_empty() => Err(invalid(field, NETWORK_A2A_UNAVAILABLE)),
        _ => Err(invalid(field, "expected \"local\" or \"remote:<addr>\"")),
    }
}

fn parse_keybinding(
    layer: &mut ConfigLayer,
    line_no: usize,
    key: &str,
    value: &str,
) -> Result<(), ConfigError> {
    let field = format!("keybindings (line {line_no})");
    let chord = parse_string(&field, key)?.trim().to_lowercase();
    if layer.keybindings.contains_key(&chord) {
        return Err(invalid(
            &field,
            format!("duplicate keybinding chord {chord:?}"),
        ));
    }
    let action = parse_string(&field, value)?;
    if chord.is_empty() || action.is_empty() {
        return Err(invalid(&field, "chord and action must be nonempty"));
    }
    if layer.keybindings.len() >= MAX_CONFIG_KEYBINDINGS && !layer.keybindings.contains_key(&chord)
    {
        return Err(invalid(
            "keybindings",
            format!("more than {MAX_CONFIG_KEYBINDINGS} entries"),
        ));
    }
    layer.keybindings.insert(chord, action);
    Ok(())
}

fn parse_setting(
    layer: &mut ConfigLayer,
    line_no: usize,
    key: &str,
    value: &str,
) -> Result<(), ConfigError> {
    let field = format!("{key} (line {line_no})");
    let already_present = match key {
        "theme" => layer.theme.is_some(),
        "tab_width" => layer.tab_width.is_some(),
        "soft_wrap" => layer.soft_wrap.is_some(),
        "autosave_interval_secs" => layer.autosave_interval_secs.is_some(),
        "a2a_network_listener" => layer.a2a_network_listener.is_some(),
        "allow_insecure_remote_agents" => layer.allow_insecure_remote_agents.is_some(),
        "agent_binding" => layer.agent_binding.is_some(),
        _ => false,
    };
    if already_present {
        return Err(invalid(&field, "duplicate configuration key"));
    }
    match key {
        "theme" => {
            let name = parse_string(&field, value)?;
            layer.theme = Some(
                Theme::parse(&name)
                    .ok_or_else(|| invalid(&field, format!("unknown theme {name:?}")))?,
            );
        }
        "tab_width" => layer.tab_width = Some(parse_uint(&field, value)?),
        "soft_wrap" => layer.soft_wrap = Some(parse_bool(&field, value)?),
        "autosave_interval_secs" => layer.autosave_interval_secs = Some(parse_uint(&field, value)?),
        "a2a_network_listener" => {
            layer.a2a_network_listener = Some(parse_local_only_bool(&field, value)?);
        }
        "allow_insecure_remote_agents" => {
            layer.allow_insecure_remote_agents = Some(parse_local_only_bool(&field, value)?);
        }
        "agent_binding" => layer.agent_binding = Some(parse_binding(&field, value)?),
        _ => return Err(invalid(&field, "unknown configuration key")),
    }
    Ok(())
}

/// Parses config file text into a partial layer.
///
/// # Errors
///
/// Returns [`ConfigError::InvalidField`] naming the offending field for any
/// size or line bound, unknown key, malformed value, or malformed table.
pub fn parse_config_layer(text: &str) -> Result<ConfigLayer, ConfigError> {
    if text.len() > MAX_CONFIG_BYTES {
        return Err(invalid(
            "config",
            format!("exceeds {MAX_CONFIG_BYTES} byte limit"),
        ));
    }
    if text.lines().count() > MAX_CONFIG_LINES {
        return Err(invalid(
            "config",
            format!("exceeds {MAX_CONFIG_LINES} line limit"),
        ));
    }

    let mut layer = ConfigLayer::default();
    let mut in_keybindings = false;
    for (index, raw_line) in text.lines().enumerate() {
        let uncommented = strip_comment(raw_line);
        let line = uncommented.trim();
        if line.is_empty() {
            continue;
        }
        let line_no = index + 1;
        if line.starts_with('[') {
            if line != "[keybindings]" {
                return Err(invalid(&format!("table (line {line_no})"), "unknown table"));
            }
            if in_keybindings {
                return Err(invalid(
                    &format!("keybindings (line {line_no})"),
                    "duplicate keybindings table",
                ));
            }
            in_keybindings = true;
            continue;
        }
        let (key, value) = match split_assignment(uncommented) {
            Ok(pair) => pair,
            Err(SplitError::UnclosedQuote(col)) => {
                return Err(invalid(
                    &format!("syntax (line {line_no})"),
                    format!("unclosed double quote '\"' at column {col}"),
                ));
            }
            Err(SplitError::MissingEquals) => {
                return Err(invalid(
                    &format!("syntax (line {line_no})"),
                    "expected key = value",
                ));
            }
        };
        let (key, value) = (key.trim(), value.trim());
        if in_keybindings {
            parse_keybinding(&mut layer, line_no, key, value)?;
        } else {
            parse_setting(&mut layer, line_no, key, value)?;
        }
    }
    Ok(layer)
}
