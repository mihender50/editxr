//! Explicit, read-only Copilot MCP session (R413M-01..12). No UI or socket host.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use editxr_core::{state::PathKey, EditorState};
use editxr_ipc::copilot::{CopilotEnterprisePolicy, CopilotIntegrationAdapter};
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::server::McpServer;
use editxr_ipc::service::CoreControlService;
use editxr_ipc::transport::{McpTransport, StdioTransport};
use editxr_ipc::{AgentRole, CapabilityPolicy};

const MAX_POLICY_BYTES: usize = 64 * 1024;
const MAX_REGISTRIES: usize = 64;

fn parse_policy(bytes: &[u8]) -> Result<CopilotEnterprisePolicy, String> {
    if bytes.len() > MAX_POLICY_BYTES {
        return Err("policy exceeds 64 KiB".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "policy must be UTF-8 JSON")?;
    let JsonValue::Object(fields) =
        JsonValue::parse(text).map_err(|_| "policy must be valid JSON")?
    else {
        return Err("policy must be a JSON object".into());
    };
    let mut policy = CopilotEnterprisePolicy::default();
    let mut seen = std::collections::HashSet::new();
    for (key, value) in fields {
        if !seen.insert(key.clone()) {
            return Err("duplicate policy field".into());
        }
        match (key.as_str(), value) {
            ("mcp_allowed", JsonValue::Bool(value)) => policy.mcp_allowed = value,
            ("allowed_registries", JsonValue::Array(values)) => {
                if values.len() > MAX_REGISTRIES {
                    return Err("policy lists more than 64 registries".into());
                }
                policy.allowed_registries = values
                    .into_iter()
                    .map(|value| match value {
                        JsonValue::String(value) => Ok(value),
                        _ => Err("allowed_registries must contain only strings".to_string()),
                    })
                    .collect::<Result<_, _>>()?;
            }
            ("organization_id", JsonValue::String(value)) => policy.organization_id = Some(value),
            ("denial_reason", JsonValue::String(value)) => policy.denial_reason = Some(value),
            _ => return Err("unknown policy field or wrong field type".into()),
        }
    }
    Ok(policy)
}

fn load_policy(path: Option<&Path>) -> Result<CopilotEnterprisePolicy, String> {
    let Some(path) = path else {
        return Ok(CopilotEnterprisePolicy::default());
    };
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Reject FIFO/device policies without blocking while opening them.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("cannot open policy: {e}"))?;
    if !file
        .metadata()
        .map_err(|e| format!("cannot inspect policy: {e}"))?
        .is_file()
    {
        return Err("policy path must be a regular file".into());
    }
    let mut bytes = Vec::new();
    file.take((MAX_POLICY_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read policy: {e}"))?;
    parse_policy(&bytes)
}

const MAX_DIAGNOSTIC_BYTES: usize = 480;

fn diagnostic(message: &str, code: u8) -> ExitCode {
    // File paths and policy text are untrusted terminal input, and errors stay one bounded line.
    let mut clean = String::new();
    for ch in message.chars().filter(|c| !c.is_control()) {
        if clean.len() + ch.len_utf8() > MAX_DIAGNOSTIC_BYTES {
            break;
        }
        clean.push(ch);
    }
    eprintln!("editxr: {clean}");
    ExitCode::from(code)
}

/// Serves one explicit session until stdin EOF, with policy checked before document open.
pub fn run(policy_path: Option<&Path>, workspace: Option<&Path>, file: &Path) -> ExitCode {
    let policy = match load_policy(policy_path) {
        Ok(policy) => policy,
        Err(error) => return diagnostic(&error, 2),
    };
    if let Err(error) = policy.verify_mcp_permitted() {
        let reason = match error.organization_id {
            Some(org) => format!("{} (organization: {org})", error.reason),
            None => error.reason,
        };
        return diagnostic(&reason, 3);
    }
    let (session, document) = match crate::Session::open(file) {
        Ok(opened) => opened,
        Err(error) => return diagnostic(&format!("cannot open document: {error}"), 1),
    };
    let workspace =
        workspace.unwrap_or_else(|| session.resolved_path().parent().unwrap_or(Path::new(".")));
    let workspace = match workspace.canonicalize() {
        Ok(path) if path.is_dir() => path,
        _ => return diagnostic("workspace must be an accessible directory", 2),
    };
    let workspace_id = workspace.to_string_lossy().into_owned();
    let mut state = EditorState {
        document,
        path_key: Some(PathKey {
            canonical_path: session.resolved_path().to_path_buf(),
            path_generation: 0,
        }),
        ..EditorState::default()
    };
    state.set_workspace_id(Some(workspace_id.clone()));
    let service = Arc::new(RwLock::new(CoreControlService::new(&mut state)));
    let adapter =
        CopilotIntegrationAdapter::for_role(workspace_id, policy, AgentRole::ReadOnly, service);
    let mut server =
        McpServer::with_policy(adapter, CapabilityPolicy::for_role(AgentRole::ReadOnly));
    let result = serve(
        &mut server,
        &mut std::io::stdin().lock(),
        &mut std::io::stdout().lock(),
    );
    server.shutdown();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => diagnostic(&format!("MCP transport: {error}"), 1),
    }
}

fn serve(
    handler: &mut impl editxr_ipc::transport::McpHandler,
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<(), String> {
    // The existing decoder enforces frame bounds; chunks also bound reply accumulation.
    struct BorrowedHandler<'a, H>(&'a mut H);
    impl<H: editxr_ipc::transport::McpHandler> editxr_ipc::transport::McpHandler
        for BorrowedHandler<'_, H>
    {
        fn handle(&mut self, request: &str) -> Option<String> {
            self.0.handle(request)
        }
    }
    let mut transport = StdioTransport::new(Limits::default());
    transport
        .start(BorrowedHandler(handler))
        .map_err(|e| e.to_string())?;
    let mut chunk = [0_u8; 8192];
    let result = loop {
        let count = match input.read(&mut chunk) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(count) => count,
            Err(error) => break Err(error.to_string()),
        };
        if count == 0 {
            if let Err(error) = transport.finish_input() {
                break Err(error.to_string());
            }
            if let Err(error) = output.flush() {
                break Err(error.to_string());
            }
            break Ok(());
        }
        let replies = match transport.feed(&chunk[..count]) {
            Ok(replies) => replies,
            Err(error) => break Err(error.to_string()),
        };
        for reply in replies {
            if let Err(error) = output.write_all(&reply) {
                let _ = transport.shutdown();
                return Err(error.to_string());
            }
        }
        if let Err(error) = output.flush() {
            break Err(error.to_string());
        }
    };
    let _ = transport.shutdown();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: untraced #413 - R413M-05/06/07/08 parsing; manifest changes explicitly deferred.
    // mutant: return the default policy instead of parsing supplied fields.
    #[test]
    fn r413m_05_06_07_08_policy_fields_are_strict_and_preserve_order() {
        assert_eq!(
            parse_policy(b"{}").unwrap(),
            CopilotEnterprisePolicy::default()
        );
        assert_eq!(
            load_policy(None).unwrap(),
            CopilotEnterprisePolicy::default()
        );
        let parsed = parse_policy(br#"{"mcp_allowed":false,"allowed_registries":["other","local","other"],"organization_id":"org-1","denial_reason":"blocked"}"#).unwrap();
        assert!(!parsed.mcp_allowed);
        assert_eq!(parsed.allowed_registries, ["other", "local", "other"]);
        assert_eq!(parsed.organization_id.as_deref(), Some("org-1"));
        assert_eq!(parsed.denial_reason.as_deref(), Some("blocked"));
        for bad in [
            b"not json".as_slice(),
            b"[]",
            b"null",
            b"{\"unknown\":true}",
            b"{\"mcp_allowed\":null}",
            b"{\"allowed_registries\":[false]}",
            b"{\"organization_id\":5}",
            b"{\"denial_reason\":false}",
            b"{\"mcp_allowed\":true,\"mcp_allowed\":false}",
            &[0xff],
        ] {
            assert!(parse_policy(bad).is_err(), "{bad:?}");
        }
    }

    // traceability: untraced #413 - R413M-07 bounds; manifest changes explicitly deferred.
    // mutant: reject exactly MAX_POLICY_BYTES or exactly MAX_REGISTRIES.
    #[test]
    fn r413m_07_policy_limits_accept_n_and_reject_n_plus_one() {
        for size in [MAX_POLICY_BYTES - 1, MAX_POLICY_BYTES, MAX_POLICY_BYTES + 1] {
            let data = format!("{{}}{}", " ".repeat(size - 2));
            assert_eq!(
                parse_policy(data.as_bytes()).is_ok(),
                size <= MAX_POLICY_BYTES
            );
        }
        for count in [0, 1, MAX_REGISTRIES - 1, MAX_REGISTRIES, MAX_REGISTRIES + 1] {
            let data = format!(
                r#"{{"allowed_registries":[{}]}}"#,
                vec!["\"local\""; count].join(",")
            );
            assert_eq!(
                parse_policy(data.as_bytes()).is_ok(),
                count <= MAX_REGISTRIES
            );
        }
    }
}
