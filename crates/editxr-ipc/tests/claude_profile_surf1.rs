//! MCP-SURF1 (ruling 1030): the Claude MCP profile names only a launcher that exists.

use editxr_ipc::claude::ClaudeMcpProfile;

// traceability: untraced - MCP-SURF1-03/04 (ruling 1030): the default Claude profile names no unknown subcommand.
#[test]
fn default_claude_profile_has_no_launcher_and_generates_no_snippet() {
    let profile = ClaudeMcpProfile::default_editxr("/repo/main");
    assert!(
        profile.args.is_empty(),
        "no `editxr mcp` subcommand exists: {:?}",
        profile.args
    );
    assert!(profile.generate_mcp_config_json().is_err());
}

// traceability: untraced - MCP-SURF1-05 (ruling 1030): an operator-supplied launcher still generates its snippet.
#[test]
fn explicit_launcher_still_generates_its_snippet() {
    let mut profile = ClaudeMcpProfile::default_editxr("/repo/main");
    profile.command = "editxr-mcp-bridge".to_owned();
    profile.args = vec!["--stdio".to_owned()];
    let snippet = profile
        .generate_mcp_config_json()
        .expect("explicit launcher generates a snippet");
    assert!(
        snippet.contains("\"command\": \"editxr-mcp-bridge\""),
        "{snippet}"
    );
    assert!(snippet.contains("\"--stdio\""), "{snippet}");
    assert!(snippet.contains("/repo/main"), "{snippet}");
}
