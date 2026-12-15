//! CLI command line parsing and validation contract (F-041).

use std::io::{Read, Write};
use std::path::PathBuf;

/// Maximum config payload accepted by the one-shot migration command (INV-011).
pub const MAX_MIGRATION_CONFIG_BYTES: usize = 1024 * 1024;

/// Logical line and word counts of a document (R935).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextStats {
    /// Lines holding at least one byte; a final newline adds no line.
    pub lines: usize,
    /// Maximal runs of non-whitespace characters (`char::is_whitespace`).
    pub words: usize,
}

/// One-pass counter behind [`document_text_stats`]; feed text pieces in
/// order (for example rope lines) without building a second copy.
#[derive(Debug, Default)]
pub struct TextStatsCounter {
    newlines: usize,
    last_is_newline: bool,
    any: bool,
    in_word: bool,
    words: usize,
}

impl TextStatsCounter {
    /// Account for the next piece of text. A BOM is not stripped here.
    pub fn feed(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.any = true;
        for ch in text.chars() {
            if ch == '\n' {
                self.newlines += 1;
            }
            if ch.is_whitespace() {
                self.in_word = false;
            } else if !self.in_word {
                self.in_word = true;
                self.words += 1;
            }
        }
        self.last_is_newline = text.ends_with('\n');
    }

    /// The counts for everything fed so far.
    #[must_use]
    pub const fn finish(&self) -> TextStats {
        let tail = self.any && !self.last_is_newline;
        TextStats {
            lines: self.newlines + tail as usize,
            words: self.words,
        }
    }
}

/// Logical lines and words of `bytes`: one pass, no copy of valid UTF-8, a
/// leading UTF-8 BOM excluded, invalid bytes decoded lossily (R935).
#[must_use]
pub fn document_text_stats(bytes: &[u8]) -> TextStats {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(bytes);
    let mut counter = TextStatsCounter::default();
    counter.feed(&String::from_utf8_lossy(bytes));
    counter.finish()
}

/// Only an explicit human opt-in in a trusted workspace can activate IPC writes.
#[must_use]
pub fn write_grant_allowed(trust: editxr_core::WorkspaceTrust, opt_in: bool) -> bool {
    trust == editxr_core::WorkspaceTrust::Trusted && opt_in
}

/// Command-line invocation intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// Start a new document with no disk path.
    New,
    /// Print version and exit.
    Version,
    /// Print help/usage and exit.
    Help,
    /// Open a document with options.
    Open {
        /// File and editor options.
        options: OpenOptions,
        /// Explicit workspace trust decision for this invocation.
        trust: editxr_core::WorkspaceTrust,
        /// Explicit process-level agent write opt-in; effective only with `--trust`.
        allow_agent_writes: bool,
        /// Disable Reviewer proposal admission for this editor process.
        disable_reviewer_proposals: bool,
        /// Opt-in loopback browser editing listener (`--web`, `F-060-OPT-01`).
        web: bool,
        /// Optional explicit loopback port (`--web-port N`, `1024..=65535`, `F-060-OPT-02`).
        web_port: Option<u16>,
    },
    /// Migrate a config payload from an explicit schema version to the current version.
    MigrateConfig {
        /// Schema version declared by the caller for the input file.
        from_version: editxr_core::SchemaVersion,
        /// Existing source file; never modified by this command.
        input: PathBuf,
        /// New destination path; an existing file is never replaced.
        output: PathBuf,
    },
    /// Inspect or update the image-generation credential (#471, ADR-471 D8).
    ImageKey {
        /// Which `image-key` sub-command to run.
        subcommand: ImageKeyCommand,
    },
    /// Launch Codex with its own permission handling on Unix.
    #[cfg(unix)]
    CodexSpawn {
        /// UTF-8 arguments passed to the Codex executable.
        args: Vec<String>,
    },
    /// Serve the opened document read-only over framed MCP stdio.
    CopilotMcp {
        /// Explicit policy file, or the default policy when omitted.
        policy: Option<PathBuf>,
        /// Optional workspace root for the session.
        workspace: Option<PathBuf>,
        /// Document to open only after policy acceptance.
        file: PathBuf,
    },
    /// Launch GitHub Copilot CLI with its own permission handling.
    CopilotSpawn {
        /// Arguments passed unchanged to the Copilot executable.
        args: Vec<String>,
    },
    /// Launch Claude Code CLI with its own permission handling.
    ClaudeSpawn {
        /// Arguments passed unchanged to the doctor-selected executable.
        args: Vec<String>,
    },
    /// Run Claude Code as a bounded headless task and normalize its completion (R1051-412).
    ClaudeHeadless {
        /// Task identifier reported in the normalized result.
        task_id: String,
        /// Wall-clock limit in seconds, 1 to 3600.
        timeout_secs: u64,
        /// Arguments passed unchanged to the doctor-selected executable.
        args: Vec<String>,
    },
    /// Serve the read-only editxr MCP server over stdio for Claude Code (F-020, #412, ruling 1093).
    ClaudeMcp {
        /// Optional explicit workspace directory (`--workspace DIR`).
        workspace: Option<PathBuf>,
        /// Target document path opened read-only through `Session::open`.
        file: PathBuf,
    },
    /// Install one optional Copilot template only at the explicitly named directory.
    CopilotInstallTemplate {
        /// Existing template content selected by the user.
        kind: editxr_ipc::copilot::CopilotAgentTemplateKind,
        /// Explicit destination directory; no config path is discovered.
        output_dir: PathBuf,
    },
    /// Attach as a stdio MCP bridge to a live editor Unix-domain socket (#1321).
    McpAttach {
        /// Optional explicit editor socket path (`--socket PATH`).
        socket: Option<PathBuf>,
        /// Role requested during `session.authenticate` (`--role`, default `reviewer`).
        role: McpAttachRole,
    },
}

/// Role requested by `editxr mcp --attach` during `session.authenticate` (#1321).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpAttachRole {
    /// Read-only / proposal ceiling (the default).
    #[default]
    Reviewer,
    /// Propose-only role.
    Proposer,
    /// Editor role; writes still require the live editor's own write grant.
    Editor,
}

impl McpAttachRole {
    /// Wire name sent in `session.authenticate` and looked up in `<socket stem>.tokens`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reviewer => "reviewer",
            Self::Proposer => "proposer",
            Self::Editor => "editor",
        }
    }
}

/// Sub-commands of `editxr image-key` (ADR-471 D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKeyCommand {
    /// Report whether a key is configured. Never prints the key.
    Status,
    /// Read a key from a no-echo prompt and store it in the OS keychain. Takes
    /// no key argument: argv is world-readable through `ps`.
    Set,
}

/// Options for opening a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOptions {
    /// Path to file.
    pub path: PathBuf,
    /// Whether file should be opened in read-only mode.
    pub readonly: bool,
    /// Optional initial line number (1-indexed).
    pub line: Option<usize>,
    /// Optional explicit workspace root path.
    pub workspace_root: Option<PathBuf>,
}

/// Applies configuration layers under the trust decision made by the CLI.
/// The file loader (#422) will supply those layers and retain the resolved
/// manager for the editor. Until then this is a prerequisite policy seam;
/// the CLI selects and reports a tier but does not activate workspace config.
///
/// # Errors
///
/// Returns a validation error without activating a partial configuration.
pub fn resolve_open_configuration(
    options: &OpenOptions,
    trust: editxr_core::WorkspaceTrust,
    layers: &[(editxr_core::ConfigSourceLayer, editxr_core::ConfigLayer)],
) -> Result<editxr_core::ConfigManager, editxr_core::ConfigError> {
    let workspace_id = options
        .workspace_root
        .as_deref()
        .or_else(|| options.path.parent())
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(
            || "unknown-workspace".to_string(),
            |path| path.display().to_string(),
        );
    let mut manager = editxr_core::ConfigManager::new();
    manager.resolve_and_apply(layers, Some(&workspace_id), trust)?;
    Ok(manager)
}

/// Errors occurring during CLI parsing and validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    /// No command provided or missing required arguments.
    MissingArgument(String),
    /// Unrecognized option or command.
    UnrecognizedArgument(String),
    /// Invalid value provided for an option (e.g. non-positive integer for `--line`).
    InvalidOptionValue {
        /// The flag name.
        option: String,
        /// The invalid value string.
        value: String,
    },
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingArgument(msg) => write!(f, "missing argument: {msg}"),
            Self::UnrecognizedArgument(arg) => write!(f, "unrecognized argument: `{arg}`"),
            Self::InvalidOptionValue { option, value } => {
                write!(f, "invalid value `{value}` for option `{option}`")
            }
        }
    }
}

impl std::error::Error for CliError {}

/// Parses command line arguments.
///
/// # Errors
///
/// Returns [`CliError`] if arguments are malformed, missing, or contain invalid option values.
pub fn parse_cli_args<I, T>(args: I) -> Result<CliCommand, CliError>
where
    I: IntoIterator<Item = T>,
    T: AsRef<str>,
{
    let args_vec: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
    if args_vec.is_empty() {
        return Ok(CliCommand::New);
    }

    let mut iter = args_vec.into_iter();
    let Some(first) = iter.next() else {
        return Ok(CliCommand::Help);
    };

    match first.as_str() {
        "--version" | "-V" => Ok(CliCommand::Version),
        "--help" | "-h" => Ok(CliCommand::Help),
        "open" => parse_open_options(iter),
        "migrate-config" => parse_migrate_config(iter),
        "image-key" => parse_image_key(iter),
        "mcp" => {
            let mut remaining = iter.peekable();
            if remaining.peek().is_some_and(|arg| arg == "--attach") {
                parse_mcp_attach(remaining)
            } else {
                parse_direct_open(std::iter::once("mcp".to_string()).chain(remaining))
            }
        }
        "integrations" => {
            let mut remaining = iter.peekable();
            if remaining.peek().is_some_and(|provider| provider == "codex") {
                parse_integrations(remaining)
            } else if remaining
                .peek()
                .is_some_and(|provider| provider == "copilot")
            {
                parse_copilot_integration(remaining)
            } else if remaining
                .peek()
                .is_some_and(|provider| provider == "claude")
            {
                parse_claude_integration(remaining)
            } else {
                parse_direct_open(std::iter::once("integrations".to_string()).chain(remaining))
            }
        }
        other if other.starts_with('-') => Err(CliError::UnrecognizedArgument(other.to_string())),
        path => parse_direct_open(std::iter::once(path.to_string()).chain(iter)),
    }
}

fn parse_claude_integration<I>(mut iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    let _provider = iter.next();
    let verb = iter.next();
    if verb.as_deref() == Some("headless") {
        return parse_claude_headless(iter);
    }
    if verb.as_deref() == Some("mcp") {
        return parse_claude_mcp(iter);
    }
    if verb.as_deref() != Some("spawn") {
        return Err(CliError::UnrecognizedArgument(
            "Claude integration command (expected spawn or headless)".into(),
        ));
    }
    let mut args: Vec<String> = iter.collect();
    if args.first().is_some_and(|arg| arg == "--") {
        args.remove(0);
    }
    Ok(CliCommand::ClaudeSpawn { args })
}

/// `mcp [--workspace DIR] FILE`: serve the read-only `McpServer` over stdio for `FILE` (F-020, #412).
fn parse_claude_mcp<I>(mut iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    let mut workspace: Option<PathBuf> = None;
    let mut file: Option<PathBuf> = None;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--help" | "-h" if workspace.is_none() && file.is_none() && iter.next().is_none() => {
                return Ok(CliCommand::Help);
            }
            "--workspace" => {
                if workspace.is_some() {
                    return Err(CliError::UnrecognizedArgument("--workspace".into()));
                }
                let dir = iter.next().filter(|v| !v.is_empty()).ok_or_else(|| {
                    CliError::MissingArgument("--workspace requires a directory path".into())
                })?;
                workspace = Some(PathBuf::from(dir));
            }
            other if other.starts_with('-') => {
                return Err(CliError::UnrecognizedArgument(other.to_string()));
            }
            path => {
                if file.is_some() {
                    return Err(CliError::UnrecognizedArgument(path.to_string()));
                }
                if path.is_empty() {
                    return Err(CliError::MissingArgument(
                        "claude mcp requires a file path".into(),
                    ));
                }
                file = Some(PathBuf::from(path));
            }
        }
    }

    let file =
        file.ok_or_else(|| CliError::MissingArgument("claude mcp requires a file path".into()))?;
    Ok(CliCommand::ClaudeMcp { workspace, file })
}

/// `mcp --attach [--socket PATH] [--role reviewer|proposer|editor]` (#1321).
fn parse_mcp_attach<I>(mut iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    let _attach = iter.next();
    let mut socket: Option<PathBuf> = None;
    let mut role: Option<McpAttachRole> = None;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--socket" => {
                if socket.is_some() {
                    return Err(CliError::UnrecognizedArgument("--socket".into()));
                }
                let path = iter
                    .next()
                    .filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or_else(|| {
                        CliError::MissingArgument("--socket requires a socket path".into())
                    })?;
                socket = Some(PathBuf::from(path));
            }
            "--role" => {
                if role.is_some() {
                    return Err(CliError::UnrecognizedArgument("--role".into()));
                }
                let value = iter.next().ok_or_else(|| {
                    CliError::MissingArgument(
                        "--role requires one of reviewer, proposer, or editor".into(),
                    )
                })?;
                let parsed = match value.as_str() {
                    "reviewer" => McpAttachRole::Reviewer,
                    "proposer" => McpAttachRole::Proposer,
                    "editor" => McpAttachRole::Editor,
                    _ => {
                        return Err(CliError::InvalidOptionValue {
                            option: "--role".into(),
                            value,
                        });
                    }
                };
                role = Some(parsed);
            }
            other => return Err(CliError::UnrecognizedArgument(other.to_string())),
        }
    }

    Ok(CliCommand::McpAttach {
        socket,
        role: role.unwrap_or_default(),
    })
}

/// `headless [--task-id ID] [--timeout-secs N] [--] ARGS...`: options come before the provider
/// arguments, which are passed on unchanged (R1051-412).
fn parse_claude_headless<I>(iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    use crate::claude_headless::{
        DEFAULT_TASK_ID, DEFAULT_TIMEOUT_SECS, MAX_TASK_ID_BYTES, MAX_TIMEOUT_SECS,
    };
    let mut iter = iter.peekable();
    let mut task_id = DEFAULT_TASK_ID.to_owned();
    let mut timeout_secs = DEFAULT_TIMEOUT_SECS;
    loop {
        match iter.peek().map(String::as_str) {
            Some("--task-id") => {
                iter.next();
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::MissingArgument("--task-id value".into()))?;
                if value.is_empty() || value.len() > MAX_TASK_ID_BYTES {
                    return Err(CliError::InvalidOptionValue {
                        option: "--task-id".into(),
                        value,
                    });
                }
                task_id = value;
            }
            Some("--timeout-secs") => {
                iter.next();
                let value = iter
                    .next()
                    .ok_or_else(|| CliError::MissingArgument("--timeout-secs value".into()))?;
                match value.parse::<u64>() {
                    Ok(secs) if (1..=MAX_TIMEOUT_SECS).contains(&secs) => timeout_secs = secs,
                    _ => {
                        return Err(CliError::InvalidOptionValue {
                            option: "--timeout-secs".into(),
                            value,
                        })
                    }
                }
            }
            Some("--") => {
                iter.next();
                break;
            }
            _ => break,
        }
    }
    Ok(CliCommand::ClaudeHeadless {
        task_id,
        timeout_secs,
        args: iter.collect(),
    })
}

fn parse_copilot_integration<I>(mut iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    let _provider = iter.next();
    match iter.next().as_deref() {
        Some("install-template") => return parse_copilot_template(iter),
        Some("mcp") => return parse_copilot_mcp(iter),
        Some("spawn") => {}
        _ => {
            return Err(CliError::UnrecognizedArgument(
                "Copilot integration command (expected spawn, mcp or install-template)".into(),
            ));
        }
    }
    let mut args: Vec<String> = iter.collect();
    if args.first().is_some_and(|arg| arg == "--") {
        args.remove(0);
    }
    Ok(CliCommand::CopilotSpawn { args })
}

fn parse_copilot_mcp(mut iter: impl Iterator<Item = String>) -> Result<CliCommand, CliError> {
    let mut policy = None;
    let mut workspace = None;
    let mut file = None;
    let mut positional = false;
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--help" | "-h" if !positional => return Ok(CliCommand::Help),
            "--" if !positional => positional = true,
            "--policy" | "--workspace" if !positional => {
                let slot = if arg == "--policy" {
                    &mut policy
                } else {
                    &mut workspace
                };
                if slot.is_some() {
                    return Err(CliError::UnrecognizedArgument(arg));
                }
                let value = iter
                    .next()
                    .filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or_else(|| CliError::MissingArgument(format!("{arg} path")))?;
                *slot = Some(PathBuf::from(value));
            }
            _ if !positional && arg.starts_with('-') => {
                return Err(CliError::UnrecognizedArgument(arg))
            }
            _ if file.is_none() && !arg.is_empty() => file = Some(PathBuf::from(arg)),
            _ => return Err(CliError::UnrecognizedArgument(arg)),
        }
    }
    Ok(CliCommand::CopilotMcp {
        policy,
        workspace,
        file: file.ok_or_else(|| CliError::MissingArgument("MCP document path".into()))?,
    })
}

fn parse_copilot_template<I>(mut iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    use editxr_ipc::copilot::CopilotAgentTemplateKind;

    let kind = iter
        .next()
        .ok_or_else(|| CliError::MissingArgument("template kind".into()))?;
    if kind == "--help" && iter.next().is_none() {
        return Ok(CliCommand::Help);
    }
    let kind = match kind.as_str() {
        "spec-reviewer" => CopilotAgentTemplateKind::SpecReviewer,
        "security-reviewer" => CopilotAgentTemplateKind::SecurityReviewer,
        "test-designer" => CopilotAgentTemplateKind::TestDesigner,
        "architecture-adversary" => CopilotAgentTemplateKind::ArchitectureAdversary,
        _ => {
            return Err(CliError::InvalidOptionValue {
                option: "template kind".into(),
                value: kind,
            });
        }
    };
    if iter.next().as_deref() != Some("--output-dir") {
        return Err(CliError::MissingArgument("--output-dir <directory>".into()));
    }
    let output_dir = iter
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| CliError::MissingArgument("--output-dir <directory>".into()))?;
    if let Some(extra) = iter.next() {
        return Err(CliError::UnrecognizedArgument(extra));
    }
    Ok(CliCommand::CopilotInstallTemplate {
        kind,
        output_dir: PathBuf::from(output_dir),
    })
}

#[cfg(unix)]
fn parse_integrations<I>(mut iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    if iter.next().as_deref() != Some("codex") {
        return Err(CliError::UnrecognizedArgument(
            "integrations provider (expected codex)".into(),
        ));
    }
    if iter.next().as_deref() != Some("spawn") {
        return Err(CliError::UnrecognizedArgument(
            "Codex integration command (expected spawn)".into(),
        ));
    }
    let mut args: Vec<String> = iter.collect();
    if args.first().is_some_and(|arg| arg == "--") {
        args.remove(0);
    }
    Ok(CliCommand::CodexSpawn { args })
}

#[cfg(not(unix))]
fn parse_integrations<I>(_iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    Err(CliError::UnrecognizedArgument(
        "Codex spawn is currently supported on Unix only".into(),
    ))
}

/// Parses `editxr image-key <status|set>`. Any further argument is rejected
/// WITHOUT being echoed, so a key typed by mistake cannot reach output or logs.
fn parse_image_key<I>(mut iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    let subcommand = match iter.next().as_deref() {
        None => {
            return Err(CliError::MissingArgument(
                "image-key requires a subcommand: status or set".into(),
            ))
        }
        Some("status") => ImageKeyCommand::Status,
        Some("set") => ImageKeyCommand::Set,
        Some(_) => {
            return Err(CliError::UnrecognizedArgument(
                "image-key subcommand (expected status or set)".into(),
            ))
        }
    };
    if iter.next().is_some() {
        return Err(CliError::UnrecognizedArgument(
            "extra image-key argument (the key is read from a no-echo prompt, never argv)".into(),
        ));
    }
    Ok(CliCommand::ImageKey { subcommand })
}

fn parse_migrate_config<I>(mut iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    let flag = iter.next().ok_or_else(|| {
        CliError::MissingArgument("migrate-config requires --from-version M.m".into())
    })?;
    if flag != "--from-version" {
        return Err(CliError::UnrecognizedArgument(flag));
    }
    let raw_version = iter
        .next()
        .ok_or_else(|| CliError::MissingArgument("--from-version requires M.m".into()))?;
    let mut parts = raw_version.split('.');
    let major = parts.next().and_then(|part| part.parse::<u32>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u32>().ok());
    if major.is_none() || minor.is_none() || parts.next().is_some() {
        return Err(CliError::InvalidOptionValue {
            option: "--from-version".into(),
            value: raw_version,
        });
    }
    let input = iter
        .next()
        .ok_or_else(|| CliError::MissingArgument("migrate-config requires an input path".into()))?;
    let output = iter.next().ok_or_else(|| {
        CliError::MissingArgument("migrate-config requires an output path".into())
    })?;
    if let Some(extra) = iter.next() {
        return Err(CliError::UnrecognizedArgument(extra));
    }
    Ok(CliCommand::MigrateConfig {
        from_version: editxr_core::SchemaVersion::new(major.unwrap(), minor.unwrap()),
        input: PathBuf::from(input),
        output: PathBuf::from(output),
    })
}

/// Migrates a bounded config file into a new path without replacing either file.
///
/// # Errors
///
/// Returns a diagnostic if input cannot be read, is invalid UTF-8 or oversized,
/// the schema version is incompatible, or the output cannot be created safely.
pub fn migrate_config_file(
    input: &std::path::Path,
    output: &std::path::Path,
    from_version: editxr_core::SchemaVersion,
) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(input)
        .map_err(|error| format!("cannot read input: {error}"))?;
    if !file
        .metadata()
        .map_err(|error| format!("cannot read input: {error}"))?
        .is_file()
    {
        return Err("cannot read input: not a regular file".into());
    }
    let mut raw = String::new();
    file.take((MAX_MIGRATION_CONFIG_BYTES + 1) as u64)
        .read_to_string(&mut raw)
        .map_err(|error| format!("cannot read UTF-8 config: {error}"))?;
    if raw.len() > MAX_MIGRATION_CONFIG_BYTES {
        return Err(format!(
            "config exceeds {MAX_MIGRATION_CONFIG_BYTES} byte limit"
        ));
    }
    let migrated = editxr_core::MigrationCoordinator::new()
        .migrate_config(&raw, from_version)
        .map_err(|error| error.to_string())?;
    let mut destination = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|error| {
            format!("cannot create output without replacing an existing file: {error}")
        })?;
    if let Err(error) = destination.write_all(migrated.as_bytes()) {
        drop(destination);
        let _ = std::fs::remove_file(output);
        return Err(format!("cannot write migrated config: {error}"));
    }
    Ok(())
}

fn parse_web_port(val: &str) -> Result<u16, CliError> {
    if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CliError::InvalidOptionValue {
            option: "--web-port".into(),
            value: val.to_owned(),
        });
    }
    let port: u16 = val.parse().map_err(|_| CliError::InvalidOptionValue {
        option: "--web-port".into(),
        value: val.to_owned(),
    })?;
    if port < 1024 {
        return Err(CliError::InvalidOptionValue {
            option: "--web-port".into(),
            value: val.to_owned(),
        });
    }
    Ok(port)
}

fn parse_open_options<I>(mut iter: I) -> Result<CliCommand, CliError>
where
    I: Iterator<Item = String>,
{
    let path_str = iter
        .next()
        .ok_or_else(|| CliError::MissingArgument("open requires a file path".into()))?;

    if path_str.starts_with('-') {
        return Err(CliError::MissingArgument(
            "open requires a file path before options".into(),
        ));
    }

    let mut readonly = false;
    let mut line = None;
    let mut workspace_root = None;
    let mut trust = editxr_core::WorkspaceTrust::Restricted;
    let mut allow_agent_writes = false;
    let mut disable_reviewer_proposals = false;
    let mut web = false;
    let mut web_port = None;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--readonly" => readonly = true,
            "--trust" => trust = editxr_core::WorkspaceTrust::Trusted,
            "--allow-agent-writes" => allow_agent_writes = true,
            "--disable-reviewer-proposals" => disable_reviewer_proposals = true,
            "--web" => web = true,
            "--web-port" => {
                let val = iter.next().ok_or_else(|| {
                    CliError::MissingArgument("--web-port requires a port number".into())
                })?;
                web_port = Some(parse_web_port(&val)?);
            }
            "--line" => {
                let val = iter.next().ok_or_else(|| {
                    CliError::MissingArgument("--line requires a line number".into())
                })?;
                let n: usize = val.parse().map_err(|_| CliError::InvalidOptionValue {
                    option: "--line".into(),
                    value: val.clone(),
                })?;
                if n == 0 {
                    return Err(CliError::InvalidOptionValue {
                        option: "--line".into(),
                        value: val,
                    });
                }
                line = Some(n);
            }
            "--workspace" => {
                let val = iter.next().ok_or_else(|| {
                    CliError::MissingArgument("--workspace requires a directory path".into())
                })?;
                workspace_root = Some(PathBuf::from(val));
            }
            other => return Err(CliError::UnrecognizedArgument(other.to_string())),
        }
    }

    if web_port.is_some() && !web {
        return Err(CliError::MissingArgument(
            "--web-port requires --web".into(),
        ));
    }

    Ok(CliCommand::Open {
        options: OpenOptions {
            path: PathBuf::from(path_str),
            readonly,
            line,
            workspace_root,
        },
        trust,
        allow_agent_writes,
        disable_reviewer_proposals,
        web,
        web_port,
    })
}

fn parse_direct_open<I>(args: I) -> Result<CliCommand, CliError>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let path_str = iter
        .next()
        .ok_or_else(|| CliError::MissingArgument("file path is required".into()))?;
    let mut readonly = false;
    let mut line = None;
    let mut workspace_root = None;
    let mut trust = editxr_core::WorkspaceTrust::Restricted;
    let mut allow_agent_writes = false;
    let mut disable_reviewer_proposals = false;
    let mut web = false;
    let mut web_port = None;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--readonly" => readonly = true,
            "--trust" => trust = editxr_core::WorkspaceTrust::Trusted,
            "--allow-agent-writes" => allow_agent_writes = true,
            "--disable-reviewer-proposals" => disable_reviewer_proposals = true,
            "--web" => web = true,
            "--web-port" => {
                let val = iter.next().ok_or_else(|| {
                    CliError::MissingArgument("--web-port requires a port number".into())
                })?;
                web_port = Some(parse_web_port(&val)?);
            }
            "--line" => {
                let val = iter.next().ok_or_else(|| {
                    CliError::MissingArgument("--line requires a line number".into())
                })?;
                let n: usize = val.parse().map_err(|_| CliError::InvalidOptionValue {
                    option: "--line".into(),
                    value: val.clone(),
                })?;
                if n == 0 {
                    return Err(CliError::InvalidOptionValue {
                        option: "--line".into(),
                        value: val,
                    });
                }
                line = Some(n);
            }
            "--workspace" => {
                let val = iter.next().ok_or_else(|| {
                    CliError::MissingArgument("--workspace requires a directory path".into())
                })?;
                workspace_root = Some(PathBuf::from(val));
            }
            other => return Err(CliError::UnrecognizedArgument(other.to_string())),
        }
    }

    if web_port.is_some() && !web {
        return Err(CliError::MissingArgument(
            "--web-port requires --web".into(),
        ));
    }

    Ok(CliCommand::Open {
        options: OpenOptions {
            path: PathBuf::from(path_str),
            readonly,
            line,
            workspace_root,
        },
        trust,
        allow_agent_writes,
        disable_reviewer_proposals,
        web,
        web_port,
    })
}

/// Validates platform, terminal TTY, and document-size guards for `--web` (`F-060-UNW-11`, `UNW-12`, `UNW-16`, `U4`).
///
/// # Errors
/// Returns a static diagnostic string (caller exits with status `2`).
pub const fn validate_web_startup_guards_for(
    is_unix: bool,
    stdin_tty: bool,
    stdout_tty: bool,
    doc_bytes: usize,
) -> Result<(), &'static str> {
    if !is_unix {
        return Err("--web is supported on Unix only");
    }
    if !stdin_tty || !stdout_tty {
        return Err("--web requires both standard input and standard output to be terminals");
    }
    if doc_bytes > editxr_core::client_text::MAX_WEB_DOC_BYTES {
        return Err("Document is over 1 MiB; --web cannot open it");
    }
    Ok(())
}

#[cfg(test)]
mod migration_cli_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn paths() -> (PathBuf, PathBuf, PathBuf) {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "editxr-migrate-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (dir.join("old.toml"), dir.join("new.toml"), dir)
    }

    // traceability: F-051-UBI-01 - explicit schema version exposes the migration operation through the CLI.
    #[test]
    fn migration_cli_requires_an_explicit_version_and_paths() {
        let parsed = parse_cli_args([
            "migrate-config",
            "--from-version",
            "0.9",
            "old.toml",
            "new.toml",
        ])
        .unwrap();
        assert_eq!(
            parsed,
            CliCommand::MigrateConfig {
                from_version: editxr_core::SchemaVersion::new(0, 9),
                input: PathBuf::from("old.toml"),
                output: PathBuf::from("new.toml"),
            }
        );
        assert!(matches!(
            parse_cli_args(["migrate-config", "old.toml", "new.toml"]),
            Err(CliError::UnrecognizedArgument(_))
        ));
    }

    // traceability: untraced - R412H-01/02/09 headless route parsing keeps provider arguments unchanged (EX-412).
    // mutant: strip every argument separator, or accept a timeout of 0.
    #[test]
    fn claude_headless_parses_options_before_the_provider_arguments() {
        assert_eq!(
            parse_cli_args(["integrations", "claude", "headless"]).unwrap(),
            CliCommand::ClaudeHeadless {
                task_id: "headless".into(),
                timeout_secs: 600,
                args: vec![],
            }
        );
        assert_eq!(
            parse_cli_args([
                "integrations",
                "claude",
                "headless",
                "--task-id",
                "t9",
                "--timeout-secs",
                "5",
                "--",
                "--print",
                "--",
                "--task-id",
                "x",
            ])
            .unwrap(),
            CliCommand::ClaudeHeadless {
                task_id: "t9".into(),
                timeout_secs: 5,
                args: vec![
                    "--print".into(),
                    "--".into(),
                    "--task-id".into(),
                    "x".into()
                ],
            }
        );
        for bad in [
            ["--timeout-secs", "0"],
            ["--timeout-secs", "3601"],
            ["--task-id", ""],
        ] {
            let mut args = vec!["integrations", "claude", "headless"];
            args.extend(bad);
            assert!(
                matches!(
                    parse_cli_args(args),
                    Err(CliError::InvalidOptionValue { .. })
                ),
                "{bad:?}"
            );
        }
        assert!(matches!(
            parse_cli_args(["integrations", "claude", "headless", "--task-id"]),
            Err(CliError::MissingArgument(_))
        ));
        assert!(matches!(
            parse_cli_args(["integrations", "claude", "other"]),
            Err(CliError::UnrecognizedArgument(_))
        ));
    }

    // traceability: F-051-UNW-01 - rejected migration leaves the input unchanged and creates no output.
    #[test]
    fn failed_config_migration_preserves_input_and_does_not_create_output() {
        let (input, output, dir) = paths();
        let original = b"theme = \"dark\"\n";
        std::fs::write(&input, original).unwrap();
        let result = migrate_config_file(&input, &output, editxr_core::SchemaVersion::new(2, 0));
        assert!(result.is_err());
        assert_eq!(std::fs::read(&input).unwrap(), original);
        assert!(!output.exists());

        let existing_output = b"leave me intact";
        std::fs::write(&output, existing_output).unwrap();
        let overwrite = migrate_config_file(&input, &output, editxr_core::SchemaVersion::new(0, 9));
        assert!(overwrite.is_err());
        assert_eq!(std::fs::read(&output).unwrap(), existing_output);
        std::fs::remove_dir_all(dir).unwrap();
    }

    // traceability: untraced - R7 #253 hardening has no EARS row yet; a FIFO migration input is refused without blocking.
    #[cfg(unix)]
    #[test]
    fn migrate_config_file_fifo_input_is_refused_without_blocking() {
        let (input, output, dir) = paths();
        let status = std::process::Command::new("mkfifo")
            .arg(&input)
            .status()
            .unwrap();
        assert!(status.success());
        let (tx, rx) = std::sync::mpsc::channel();
        let (thread_input, thread_output) = (input.clone(), output.clone());
        std::thread::spawn(move || {
            let _ = tx.send(migrate_config_file(
                &thread_input,
                &thread_output,
                editxr_core::SchemaVersion::new(0, 9),
            ));
        });
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("migrate_config_file must not block on a FIFO input");
        let error = result.expect_err("a FIFO input must be refused");
        assert!(error.contains("not a regular file"), "{error}");
        assert!(!output.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    // traceability: F-051-UBI-01 - successful migration writes the transformed payload to a distinct new file.
    #[test]
    fn config_migration_writes_current_schema_without_replacing_input() {
        let (input, output, dir) = paths();
        let original = b"theme = \"dark\"\n";
        std::fs::write(&input, original).unwrap();
        migrate_config_file(&input, &output, editxr_core::SchemaVersion::new(0, 9)).unwrap();
        let migrated = std::fs::read_to_string(&output).unwrap();
        assert!(migrated.contains("tab_width = 4"));
        assert!(migrated.contains("a2a_network_listener = false"));
        assert_eq!(std::fs::read(&input).unwrap(), original);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod codex_spawn_cli_tests {
    use super::*;

    // traceability: untraced - CLI spawn parsing is outside F-019's App Server EARS requirements.
    #[test]
    fn codex_spawn_cli_parses_and_rejects_invalid_paths() {
        #[cfg(unix)]
        {
            assert_eq!(
                parse_cli_args(["integrations", "codex", "spawn"]).unwrap(),
                CliCommand::CodexSpawn { args: vec![] }
            );
            assert_eq!(
                parse_cli_args(["integrations", "codex", "spawn", "--print", "fixture"]).unwrap(),
                CliCommand::CodexSpawn {
                    args: vec!["--print".into(), "fixture".into()]
                }
            );
            assert_eq!(
                parse_cli_args(["integrations", "codex", "spawn", "--", "--", "fixture",]).unwrap(),
                CliCommand::CodexSpawn {
                    args: vec!["--".into(), "fixture".into()]
                }
            );
            assert!(matches!(
                parse_cli_args(["integrations"]),
                Ok(CliCommand::Open { options, .. })
                    if options.path.as_os_str() == std::ffi::OsStr::new("integrations")
            ));
            assert!(matches!(
                parse_cli_args(["integrations", "codex"]),
                Err(CliError::UnrecognizedArgument(_))
            ));
            assert!(matches!(
                parse_cli_args(["integrations", "codex", "connect"]),
                Err(CliError::UnrecognizedArgument(_))
            ));
            assert!(matches!(
                parse_cli_args(["integrations", "other", "spawn"]),
                Err(CliError::UnrecognizedArgument(_))
            ));
        }

        #[cfg(not(unix))]
        assert!(matches!(
            parse_cli_args(["integrations", "codex", "spawn"]),
            Err(CliError::UnrecognizedArgument(_))
        ));
    }
}

#[cfg(test)]
mod image_key_cli_tests {
    use super::*;

    const CANARY: &str = "CANARY-KEY-7f3a9c0d51e84b26";

    // traceability: untraced - image-key status and set parse with no key argument; argv rejection is covered by the adjacent test
    #[test]
    fn image_key_subcommands_parse_without_arguments() {
        for (word, expected) in [
            ("status", ImageKeyCommand::Status),
            ("set", ImageKeyCommand::Set),
        ] {
            assert_eq!(
                parse_cli_args(["image-key", word]),
                Ok(CliCommand::ImageKey {
                    subcommand: expected
                })
            );
        }
    }

    // traceability: F-059-UBI-05 - no key on argv: a key argument is rejected and never echoed.
    #[test]
    fn image_key_rejects_a_key_on_argv_without_echoing_it() {
        for args in [
            vec!["image-key", "set", CANARY],
            vec!["image-key", "status", CANARY],
            vec!["image-key", CANARY],
        ] {
            let err = parse_cli_args(args).unwrap_err();
            assert!(matches!(err, CliError::UnrecognizedArgument(_)));
            assert!(
                !format!("{err} {err:?}").contains(CANARY),
                "key echoed: {err}"
            );
        }
    }

    // traceability: untraced - image-key with no subcommand is rejected; this is CLI shape, not the argv-key rule
    #[test]
    fn image_key_requires_a_subcommand() {
        assert!(matches!(
            parse_cli_args(["image-key"]),
            Err(CliError::MissingArgument(_))
        ));
    }
}

#[cfg(test)]
mod copilot_cli_tests {
    use super::*;

    // traceability: untraced #413 - R413M-01/12 parser contract; manifest update is out of scope.
    // mutant: remove the mcp parser arm.
    #[test]
    fn r413m_01_12_copilot_mcp_parser_accepts_only_the_session_options() {
        assert!(parse_cli_args(["integrations", "copilot", "mcp", "doc.md"]).is_ok());
        assert!(parse_cli_args([
            "integrations",
            "copilot",
            "mcp",
            "--policy",
            "p.json",
            "--workspace",
            ".",
            "doc.md"
        ])
        .is_ok());
        for args in [
            vec![],
            vec!["--policy"],
            vec!["--workspace"],
            vec!["--allow-agent-writes", "doc.md"],
            vec!["one", "two"],
            vec!["--policy", "a", "--policy", "b", "doc.md"],
        ] {
            assert!(
                parse_cli_args(["integrations", "copilot", "mcp"].into_iter().chain(args)).is_err()
            );
        }
    }

    // traceability: untraced - CLI syntax is not a functional Copilot requirement (EX-002-g1).
    #[test]
    fn copilot_spawn_cli_parses_provider_and_forwards_arguments() {
        assert_eq!(
            parse_cli_args([
                "integrations",
                "copilot",
                "spawn",
                "--",
                "--allow-all-tools",
                "fixture prompt",
            ]),
            Ok(CliCommand::CopilotSpawn {
                args: vec!["--allow-all-tools".into(), "fixture prompt".into()],
            })
        );
        assert_eq!(
            parse_cli_args(["integrations", "copilot", "spawn"]),
            Ok(CliCommand::CopilotSpawn { args: Vec::new() })
        );
        // mutant: strip every `--` instead of only the option separator.
        assert_eq!(
            parse_cli_args(["integrations", "copilot", "spawn", "--", "--", "x"]),
            Ok(CliCommand::CopilotSpawn {
                args: vec!["--".into(), "x".into()],
            })
        );
    }

    // traceability: untraced - legacy direct-open parsing is independent of F-021 (EX-002-g1).
    #[test]
    fn integrations_path_falls_back_to_direct_open() {
        assert_eq!(
            parse_cli_args(["integrations"]),
            Ok(CliCommand::Open {
                options: OpenOptions {
                    path: PathBuf::from("integrations"),
                    readonly: false,
                    line: None,
                    workspace_root: None,
                },
                trust: editxr_core::WorkspaceTrust::Restricted,
                allow_agent_writes: false,
                disable_reviewer_proposals: false,
                web: false,
                web_port: None,
            })
        );
        assert_eq!(
            parse_cli_args(["integrations", "--readonly"]),
            Ok(CliCommand::Open {
                options: OpenOptions {
                    path: PathBuf::from("integrations"),
                    readonly: true,
                    line: None,
                    workspace_root: None,
                },
                trust: editxr_core::WorkspaceTrust::Restricted,
                allow_agent_writes: false,
                disable_reviewer_proposals: false,
                web: false,
                web_port: None,
            })
        );
    }

    // traceability: F-026-UNW-01 - only the explicit host startup option disables Reviewer proposal admission.
    #[test]
    fn reviewer_proposal_policy_is_an_explicit_open_option() {
        for args in [
            vec!["open", "doc.md", "--disable-reviewer-proposals"],
            vec!["doc.md", "--disable-reviewer-proposals"],
        ] {
            assert!(matches!(
                parse_cli_args(args),
                Ok(CliCommand::Open {
                    disable_reviewer_proposals: true,
                    ..
                })
            ));
        }
        assert!(matches!(
            parse_cli_args(["open", "doc.md"]),
            Ok(CliCommand::Open {
                disable_reviewer_proposals: false,
                ..
            })
        ));
    }

    // traceability: untraced - invalid Copilot CLI verbs are parser syntax checks (EX-002-g1).
    #[test]
    fn copilot_integration_rejects_missing_or_unknown_verb_without_echoing_input() {
        let expected = Err(CliError::UnrecognizedArgument(
            "Copilot integration command (expected spawn, mcp or install-template)".into(),
        ));
        assert_eq!(parse_cli_args(["integrations", "copilot"]), expected);
        assert_eq!(parse_cli_args(["integrations", "copilot", "run"]), expected);
    }
    // traceability: F-060 - F-060-OPT-01/OPT-02/OPT-03/UNW-11/UNW-12/UNW-13/UNW-14/UNW-16/UNW-17 U4 web CLI flag validation, non-Unix/TTY/1 MiB guards, and config unknown-key rejection
    // mutant: M2 allow --web-port without --web, allow port < 1024, or allow non-Unix/non-TTY/--web >1 MiB
    #[test]
    fn u4_web_cli_flags_and_startup_guards() {
        for args in [vec!["open", "doc.md", "--web"], vec!["doc.md", "--web"]] {
            assert!(matches!(
                parse_cli_args(args),
                Ok(CliCommand::Open {
                    web: true,
                    web_port: None,
                    ..
                })
            ));
        }
        for args in [
            vec!["open", "doc.md", "--web", "--web-port", "48123"],
            vec!["doc.md", "--web-port", "48123", "--web"],
        ] {
            assert!(matches!(
                parse_cli_args(args),
                Ok(CliCommand::Open {
                    web: true,
                    web_port: Some(48123),
                    ..
                })
            ));
        }
        // Bad --web-port forms must fail (exit 2 at binary boundary; UNW-13, UNW-14, S-WEB-04).
        for bad in [
            vec!["open", "doc.md", "--web-port", "48123"],
            vec!["doc.md", "--web-port", "48123"],
            vec!["open", "doc.md", "--web", "--web-port", "0"],
            vec!["open", "doc.md", "--web", "--web-port", "80"],
            vec!["open", "doc.md", "--web", "--web-port", "1023"],
            vec!["open", "doc.md", "--web", "--web-port", "65536"],
            vec!["open", "doc.md", "--web", "--web-port", "abc"],
            vec!["open", "doc.md", "--web", "--web-port", "+48123"],
            vec!["open", "doc.md", "--web", "--web-port", "0.0.0.0:48123"],
            vec!["open", "doc.md", "--web", "--web-port", "::1:48123"],
            vec!["open", "doc.md", "--web", "--web-port"],
        ] {
            assert!(
                parse_cli_args(bad.clone()).is_err(),
                "expected error for {bad:?}"
            );
        }

        // U4 startup guards: non-Unix, non-TTY stdin, non-TTY stdout, >1 MiB document.
        assert!(validate_web_startup_guards_for(false, true, true, 100).is_err());
        assert!(validate_web_startup_guards_for(true, false, true, 100).is_err());
        assert!(validate_web_startup_guards_for(true, true, false, 100).is_err());
        assert_eq!(
            validate_web_startup_guards_for(true, true, true, 1_048_577),
            Err("Document is over 1 MiB; --web cannot open it")
        );
        assert_eq!(
            validate_web_startup_guards_for(true, true, true, 1_048_576),
            Ok(())
        );

        // UNW-17 / S-WEB-09: config key web_listener = true must be rejected as unknown key.
        assert!(editxr_core::config_file::parse_config_layer("web_listener = true\n").is_err());
    }
}

#[cfg(test)]
mod text_stats_tests {
    use super::{document_text_stats, TextStats, TextStatsCounter};

    fn st(bytes: &[u8]) -> (usize, usize) {
        let s = document_text_stats(bytes);
        (s.lines, s.words)
    }

    // traceability: untraced - R935-STATS-01 live in the slice spec; spec/ manifests are outside Touches
    #[test]
    fn text_stats_trailing_newline_is_not_an_extra_line() {
        assert_eq!(st(b"a\nb\n"), (2, 2));
        assert_eq!(st(b"a\nb"), (2, 2));
    }

    // traceability: untraced - R935-STATS-01 live in the slice spec; spec/ manifests are outside Touches
    #[test]
    fn text_stats_empty_document_is_zero_lines_zero_words() {
        assert_eq!(document_text_stats(b""), TextStats { lines: 0, words: 0 });
    }

    // traceability: untraced - R935-STATS-01 live in the slice spec; spec/ manifests are outside Touches
    #[test]
    fn text_stats_single_newline_and_double_newline_counts() {
        assert_eq!(st(b"\n"), (1, 0));
        assert_eq!(st(b"\n\n"), (2, 0));
        assert_eq!(st(b"  \t "), (1, 0));
    }

    // traceability: untraced - R935-STATS-02 live in the slice spec; spec/ manifests are outside Touches
    #[test]
    fn text_stats_words_ignore_markdown_syntax() {
        assert_eq!(st(b"# Title"), (1, 2));
        assert_eq!(st(b"**x**"), (1, 1));
        assert_eq!(st(b"# Title here\n\n**bold** text\n"), (3, 5));
    }

    // traceability: untraced - R935-STATS-02 live in the slice spec; spec/ manifests are outside Touches
    #[test]
    fn text_stats_crlf_and_lf_agree() {
        assert_eq!(st(b"a b\r\nc\r\n\r\nd"), st(b"a b\nc\n\nd"));
        assert_eq!(st(b"a b\r\nc\r\n\r\nd"), (4, 4));
    }

    // traceability: untraced - R935-STATS-03 live in the slice spec; spec/ manifests are outside Touches
    #[test]
    fn text_stats_bom_is_not_counted() {
        assert_eq!(st(b"\xEF\xBB\xBFhello\n"), (1, 1));
        assert_eq!(st(b"\xEF\xBB\xBF"), (0, 0));
        assert_eq!(st(b"\xEF\xBB\xBF hello"), (1, 1));
    }

    // traceability: untraced - R935-STATS-05 live in the slice spec; spec/ manifests are outside Touches
    #[test]
    fn text_stats_lone_cr_nbsp_and_u2028_do_not_panic() {
        // A lone CR is whitespace but not a line break.
        assert_eq!(st(b"a\rb"), (1, 2));
        assert_eq!(st("a\u{a0}b".as_bytes()), (1, 2));
        assert_eq!(st("a\u{3000}b\tc".as_bytes()), (1, 3));
        assert_eq!(st("a\u{2028}b".as_bytes()), (1, 2));
        assert_eq!(st(b"a\xFFb \xC3"), (1, 2));
    }

    // traceability: untraced - R935-STATS-01 R935-STATS-02 live in the slice spec; spec/ manifests are outside Touches
    #[test]
    fn text_stats_large_and_chunked_inputs_agree() {
        let line = "word another\n";
        let big = line.repeat(64 * 1024 / line.len() + 1);
        let n = big.len() / line.len();
        assert_eq!(st(big.as_bytes()), (n, 2 * n));
        // Words spanning feed boundaries count once.
        let mut c = TextStatsCounter::default();
        c.feed("ab");
        c.feed("cd ef");
        c.feed("");
        c.feed("\n");
        assert_eq!(c.finish(), TextStats { lines: 1, words: 2 });
    }
}

#[cfg(test)]
mod mcp_attach_cli_tests {
    use super::{parse_cli_args, CliCommand, CliError, McpAttachRole, OpenOptions};
    use std::path::PathBuf;

    // mutant: route bare `editxr mcp` to parse_mcp_attach instead of parse_direct_open
    // traceability: untraced #1321 - R9 bare `editxr mcp` opens file `mcp`
    #[test]
    fn bare_mcp_still_opens_file_named_mcp() {
        let parsed = parse_cli_args(["mcp"]).expect("parse bare mcp");
        assert!(matches!(
            parsed,
            CliCommand::Open {
                options: OpenOptions { ref path, .. },
                ..
            } if path == &PathBuf::from("mcp")
        ));
    }

    // mutant: default --role to Editor instead of Reviewer
    // traceability: untraced #1321 - R9 valid `--attach` flags and default reviewer role
    #[test]
    fn mcp_attach_parses_defaults_and_explicit_options() {
        assert_eq!(
            parse_cli_args(["mcp", "--attach"]),
            Ok(CliCommand::McpAttach {
                socket: None,
                role: McpAttachRole::Reviewer,
            })
        );
        assert_eq!(
            parse_cli_args([
                "mcp",
                "--attach",
                "--socket",
                "/tmp/editxr.1000.42.sock",
                "--role",
                "editor",
            ]),
            Ok(CliCommand::McpAttach {
                socket: Some(PathBuf::from("/tmp/editxr.1000.42.sock")),
                role: McpAttachRole::Editor,
            })
        );
        assert_eq!(
            parse_cli_args(["mcp", "--attach", "--role", "proposer"]),
            Ok(CliCommand::McpAttach {
                socket: None,
                role: McpAttachRole::Proposer,
            })
        );
    }

    // mutant: ignore unknown trailing arguments in parse_mcp_attach
    // traceability: untraced #1321 - R9 unknown/duplicate/missing args rejected on `mcp --attach`
    #[test]
    fn mcp_attach_rejects_extra_or_invalid_arguments() {
        assert_eq!(
            parse_cli_args(["mcp", "--attach", "extra"]),
            Err(CliError::UnrecognizedArgument("extra".into()))
        );
        assert_eq!(
            parse_cli_args(["mcp", "--attach", "--unknown"]),
            Err(CliError::UnrecognizedArgument("--unknown".into()))
        );
        assert_eq!(
            parse_cli_args(["mcp", "--attach", "--attach"]),
            Err(CliError::UnrecognizedArgument("--attach".into()))
        );
        assert_eq!(
            parse_cli_args(["mcp", "--attach", "--role", "admin"]),
            Err(CliError::InvalidOptionValue {
                option: "--role".into(),
                value: "admin".into(),
            })
        );
        assert!(matches!(
            parse_cli_args(["mcp", "--attach", "--socket"]),
            Err(CliError::MissingArgument(_))
        ));
        assert!(matches!(
            parse_cli_args(["mcp", "--attach", "--socket", "--role", "editor"]),
            Err(CliError::MissingArgument(_))
        ));
        assert!(matches!(
            parse_cli_args(["mcp", "--attach", "--role"]),
            Err(CliError::MissingArgument(_))
        ));
        assert!(matches!(
            parse_cli_args(["mcp", "--attach", "--role", "reviewer", "--role", "editor"]),
            Err(CliError::UnrecognizedArgument(_))
        ));
        assert!(matches!(
            parse_cli_args(["mcp", "--attach", "--socket", "/tmp/a", "--socket", "/tmp/b"]),
            Err(CliError::UnrecognizedArgument(_))
        ));
    }
}
