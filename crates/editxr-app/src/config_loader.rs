//! Configuration file discovery and loading (F-032, #422, ADR-390-003 O2).
//!
//! Apple + XDG with documented precedence. The user file is the first existing
//! candidate of:
//!
//! | Platform | Candidates, in order |
//! |----------|----------------------|
//! | macOS    | `~/Library/Application Support/editxr/config.toml`, then XDG |
//! | Linux    | XDG: `$XDG_CONFIG_HOME/editxr/config.toml`, else `~/.config/editxr/config.toml` |
//! | Windows  | `%APPDATA%\editxr\config.toml` |
//!
//! ADR-390-003 note: Windows configuration roams under APPDATA; state and
//! recovery remain under LOCALAPPDATA (ADR-014).
//!
//! Load order is user layer, then the workspace layer `<workspace>/.editxr/config.toml`;
//! `editxr_core::resolve_configuration` applies the workspace trust tier
//! (ADR-390-004) on top. An unreadable or invalid file never aborts startup:
//! that layer is skipped and reported (F-032-STA-01), so the editor continues
//! on safe defaults.

use std::io::Read;
use std::path::{Path, PathBuf};

use editxr_core::config_file::{parse_config_layer, MAX_CONFIG_BYTES};
use editxr_core::{ConfigLayer, ConfigSourceLayer};
use editxr_imagegen::ProviderSelection;

/// Config file name inside every config directory.
pub const CONFIG_FILE_NAME: &str = "config.toml";

/// Maximum number of language server configurations accepted in user config (INV-011, R935-LSP-01).
pub const MAX_LSP_SERVERS: usize = 16;
/// Maximum number of direct arguments accepted for one language server (INV-011, R935-LSP-01).
pub const MAX_LSP_ARGS: usize = 32;
/// Maximum byte length of a language server executable path or single argument (INV-011, R935-LSP-01).
pub const MAX_LSP_ARG_BYTES: usize = 1024;

/// User-configured stdio language server specification for one language ID (R935-LSP-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspServerSpec {
    /// Document language identifier (for example `"markdown"` or `"rust"`).
    pub language_id: String,
    /// Configured executable path (must be a normalized absolute path).
    pub command: PathBuf,
    /// Direct argument vector passed to the child process without a shell.
    pub args: Vec<String>,
    /// Configured transport name (empty or `"stdio"`; network/plugin transports are refused).
    pub transport: String,
}

fn has_plugin_extension(candidate: &str) -> bool {
    Path::new(candidate)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "dylib" | "so" | "dll" | "wasm"
            )
        })
}

fn has_raw_dot_or_parent_component(cmd_str: &str) -> bool {
    cmd_str
        .split(std::path::is_separator)
        .any(|segment| matches!(segment, "." | ".."))
}

fn validate_lsp_args(args: &[String]) -> Result<(), String> {
    if args.len() > MAX_LSP_ARGS {
        return Err(format!(
            "LSP refused: argument count {} exceeds MAX_LSP_ARGS ({MAX_LSP_ARGS})",
            args.len()
        ));
    }
    for arg in args {
        if arg.len() > MAX_LSP_ARG_BYTES || arg.chars().any(char::is_control) {
            return Err(
                "LSP refused: argument exceeds MAX_LSP_ARG_BYTES or contains control characters"
                    .to_owned(),
            );
        }
        let lower_arg = arg.trim().to_ascii_lowercase();
        if matches!(
            lower_arg.as_str(),
            "-c" | "-lc" | "/c" | "-command" | "-encodedcommand" | "--eval" | "-e"
        ) {
            return Err(
                "LSP refused: shell command interpolation flags are not permitted".to_owned(),
            );
        }
        if lower_arg.starts_with("tcp://")
            || lower_arg.starts_with("ws://")
            || lower_arg.starts_with("wss://")
            || lower_arg.starts_with("http://")
            || lower_arg.starts_with("https://")
            || lower_arg.starts_with("--socket")
            || lower_arg.starts_with("--port")
            || lower_arg.starts_with("--host")
            || lower_arg.contains("127.0.0.1:")
            || lower_arg.contains("localhost:")
        {
            return Err(
                "LSP refused: network transports and socket flags are not permitted".to_owned(),
            );
        }
        if lower_arg.starts_with("--plugin")
            || lower_arg.starts_with("--load-plugin")
            || has_plugin_extension(&lower_arg)
        {
            return Err("LSP refused: in-process plugins are not permitted".to_owned());
        }
    }
    Ok(())
}

/// Validates a language server launch specification against R935-LSP-01 safety rules.
///
/// # Errors
///
/// Returns a human-readable refusal message when the configuration layer is not
/// `ConfigSourceLayer::User`, the executable path is not a normalized absolute path,
/// a shell wrapper or command interpolation flag is present, a network or plugin
/// transport is requested, or argument bounds are exceeded.
pub fn validate_lsp_server_spec(
    spec: &LspServerSpec,
    source: ConfigSourceLayer,
) -> Result<(), String> {
    if source != ConfigSourceLayer::User {
        return Err(
            "LSP refused: workspace configuration cannot define or override language server command"
                .to_owned(),
        );
    }
    if spec.language_id.is_empty()
        || spec.language_id.len() > 64
        || !spec
            .language_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("LSP refused: invalid language identifier".to_owned());
    }
    let transport = spec.transport.trim();
    if !transport.is_empty() && transport != "stdio" {
        return Err(format!(
            "LSP refused: network or non-stdio transport {transport:?} is not permitted"
        ));
    }
    let cmd_str = spec
        .command
        .to_str()
        .ok_or_else(|| "LSP refused: executable path must be valid UTF-8".to_owned())?;
    if cmd_str.is_empty()
        || cmd_str.len() > MAX_LSP_ARG_BYTES
        || cmd_str.chars().any(char::is_control)
    {
        return Err(
            "LSP refused: executable path is empty, oversized, or contains control characters"
                .to_owned(),
        );
    }
    if !spec.command.is_absolute()
        || has_raw_dot_or_parent_component(cmd_str)
        || spec.command.components().any(|comp| {
            matches!(
                comp,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err("LSP refused: executable path must be a normalized absolute path".to_owned());
    }
    let lower_cmd = cmd_str.to_ascii_lowercase();
    if lower_cmd.starts_with("plugin:") || has_plugin_extension(&lower_cmd) {
        return Err(
            "LSP refused: in-process plugins and dynamic libraries are not permitted".to_owned(),
        );
    }
    let bin_name = spec
        .command
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        bin_name.as_str(),
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "fish"
            | "ksh"
            | "csh"
            | "tcsh"
            | "cmd"
            | "cmd.exe"
            | "powershell"
            | "powershell.exe"
            | "pwsh"
            | "pwsh.exe"
            | "env"
    ) {
        return Err(
            "LSP refused: shell wrappers and command interpolation are not permitted".to_owned(),
        );
    }
    validate_lsp_args(&spec.args)
}

/// Environment inputs for discovery, injected so discovery stays testable.
#[derive(Debug, Clone, Default)]
pub struct ConfigEnv {
    /// `"macos"`, `"linux"`, `"windows"`, as in `std::env::consts::OS`.
    pub os: String,
    /// User home directory.
    pub home: Option<PathBuf>,
    /// `XDG_CONFIG_HOME`; ignored unless absolute (XDG basedir spec).
    pub xdg_config_home: Option<PathBuf>,
    /// `APPDATA` (Windows).
    pub appdata: Option<PathBuf>,
}

impl ConfigEnv {
    /// Reads the real process environment.
    #[must_use]
    pub fn from_process() -> Self {
        #[cfg(windows)]
        {
            windows_config_env(|name| std::env::var_os(name).map(PathBuf::from))
        }
        #[cfg(not(windows))]
        {
            let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
            Self {
                os: std::env::consts::OS.to_string(),
                home: var("HOME"),
                xdg_config_home: var("XDG_CONFIG_HOME"),
                appdata: None,
            }
        }
    }
}

// Production Windows environment discovery is compiled only on Windows;
// tests inject a map so this policy can also be verified on other hosts.
#[cfg(any(windows, test))]
fn windows_config_env(mut lookup: impl FnMut(&str) -> Option<PathBuf>) -> ConfigEnv {
    ConfigEnv {
        os: "windows".to_string(),
        home: lookup("USERPROFILE"),
        xdg_config_home: None,
        appdata: lookup("APPDATA"),
    }
}

#[cfg(test)]
mod lsp_duplicate_assignment_tests;

#[cfg(test)]
mod tests {
    use super::{user_config_candidates, windows_config_env};
    use std::collections::HashMap;
    use std::path::PathBuf;

    // traceability: F-032-UBI-02 - Windows uses injected APPDATA for roaming config, never LOCALAPPDATA state paths.
    #[test]
    fn windows_config_path_uses_injected_roaming_appdata() {
        let vars = HashMap::from([
            ("APPDATA", PathBuf::from("roaming")),
            ("LOCALAPPDATA", PathBuf::from("local-state")),
            ("USERPROFILE", PathBuf::from("profile")),
            ("XDG_CONFIG_HOME", PathBuf::from("xdg")),
        ]);
        let env = windows_config_env(|key| vars.get(key).cloned());
        assert_eq!(
            user_config_candidates(&env),
            vec![PathBuf::from("roaming").join("editxr").join("config.toml")]
        );
        let missing = windows_config_env(|key| {
            if key == "APPDATA" {
                None
            } else {
                vars.get(key).cloned()
            }
        });
        assert!(user_config_candidates(&missing).is_empty());
    }
}

/// User config candidates, highest precedence first.
#[must_use]
pub fn user_config_candidates(env: &ConfigEnv) -> Vec<PathBuf> {
    let xdg = || {
        let base = env
            .xdg_config_home
            .clone()
            .filter(|path| path.is_absolute())
            .or_else(|| env.home.as_ref().map(|home| home.join(".config")))?;
        Some(base.join("editxr").join(CONFIG_FILE_NAME))
    };
    let mut out = Vec::new();
    match env.os.as_str() {
        "macos" => {
            if let Some(home) = &env.home {
                out.push(
                    home.join("Library")
                        .join("Application Support")
                        .join("editxr")
                        .join(CONFIG_FILE_NAME),
                );
            }
            out.extend(xdg());
        }
        "windows" => {
            if let Some(appdata) = &env.appdata {
                out.push(appdata.join("editxr").join(CONFIG_FILE_NAME));
            }
        }
        _ => out.extend(xdg()),
    }
    out
}

/// Workspace config path for a workspace root.
#[must_use]
pub fn workspace_config_path(root: &Path) -> PathBuf {
    root.join(".editxr").join(CONFIG_FILE_NAME)
}

/// Result of loading: layers to resolve plus problems to report.
#[derive(Debug, Default)]
pub struct LoadedConfig {
    /// Provider choices staged with their corresponding validated layers.
    pub image_providers: Vec<Option<ProviderSelection>>,
    /// Layers in load order (user, then workspace).
    pub layers: Vec<(ConfigSourceLayer, ConfigLayer)>,
    /// Human-readable load problems; each skipped a layer (F-032-STA-01).
    pub problems: Vec<String>,
    /// Files that contributed a layer.
    pub sources: Vec<PathBuf>,
    /// Validated user-layer LSP server configurations (R935-LSP-01).
    pub lsp_servers: Vec<LspServerSpec>,
    /// Refusal diagnostics for invalid or workspace-layer LSP server entries (R935-LSP-01).
    pub lsp_refusals: Vec<String>,
}

enum ReadOutcome {
    Missing,
    Text(String),
    Failed(String),
}

fn read_bounded(path: &Path) -> ReadOutcome {
    // R7 (#253): a FIFO at a repository-controlled path must not block startup,
    // so open non-blocking and accept regular files only.
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ReadOutcome::Missing,
        Err(error) => return ReadOutcome::Failed(format!("cannot open: {error}")),
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return ReadOutcome::Failed("not a regular file".to_string()),
        Err(error) => return ReadOutcome::Failed(format!("cannot stat: {error}")),
    }
    let mut raw = String::new();
    if let Err(error) = file
        .take((MAX_CONFIG_BYTES + 1) as u64)
        .read_to_string(&mut raw)
    {
        return ReadOutcome::Failed(format!("cannot read UTF-8 text: {error}"));
    }
    if raw.len() > MAX_CONFIG_BYTES {
        return ReadOutcome::Failed(format!("exceeds {MAX_CONFIG_BYTES} byte limit"));
    }
    ReadOutcome::Text(raw)
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_string = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_string = !in_string,
            '#' if !in_string => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_quoted_str(raw: &str) -> Option<String> {
    raw.trim()
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .filter(|s| !s.contains('"') && !s.contains('\\'))
        .map(str::to_owned)
}

fn parse_quoted_str_array(raw: &str) -> Option<Vec<String>> {
    let inner = raw.trim().strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in inner.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            ',' if !in_quotes => {
                out.push(parse_quoted_str(&current)?);
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if in_quotes {
        return None;
    }
    if !current.trim().is_empty() {
        out.push(parse_quoted_str(&current)?);
    }
    Some(out)
}

#[derive(Default)]
struct StagedLspSection {
    servers: Vec<LspServerSpec>,
    refusals: Vec<String>,
    saw_workspace_table: bool,
}

#[derive(Default)]
struct SeenLspKeys(u8);

impl SeenLspKeys {
    const LANGUAGE_ID: u8 = 1 << 0;
    const COMMAND: u8 = 1 << 1;
    const ARGS: u8 = 1 << 2;
    const TRANSPORT: u8 = 1 << 3;
    const PLUGIN: u8 = 1 << 4;

    fn mark_if_consumed(&mut self, key: &str) -> Option<bool> {
        let bit = match key {
            "language_id" => Self::LANGUAGE_ID,
            "command" => Self::COMMAND,
            "args" => Self::ARGS,
            "transport" => Self::TRANSPORT,
            "plugin" => Self::PLUGIN,
            _ => return None,
        };
        let was_seen = (self.0 & bit) != 0;
        self.0 |= bit;
        Some(was_seen)
    }
}

struct LspStanzaState {
    lang: Option<String>,
    cmd: Option<String>,
    args: Vec<String>,
    transport: String,
    seen: SeenLspKeys,
}

impl Default for LspStanzaState {
    fn default() -> Self {
        Self {
            lang: None,
            cmd: None,
            args: Vec::new(),
            transport: String::from("stdio"),
            seen: SeenLspKeys::default(),
        }
    }
}

fn flush_lsp_table(
    staged: &mut StagedLspSection,
    source: ConfigSourceLayer,
    path: &Path,
    stanza: &mut LspStanzaState,
) {
    let lang = stanza.lang.take();
    let command = stanza.cmd.take();
    let args = std::mem::take(&mut stanza.args);
    let transport = std::mem::replace(&mut stanza.transport, String::from("stdio"));
    stanza.seen = SeenLspKeys::default();
    let Some(language_id) = lang else {
        return;
    };
    if source != ConfigSourceLayer::User {
        staged.saw_workspace_table = true;
        staged.servers.clear();
        staged.refusals.push(format!(
            "{}: LSP refused: workspace configuration cannot define or override language server command",
            path.display()
        ));
        return;
    }
    let spec = LspServerSpec {
        language_id,
        command: PathBuf::from(command.unwrap_or_default()),
        args,
        transport,
    };
    match validate_lsp_server_spec(&spec, source) {
        Ok(()) => {
            if staged.servers.len() >= MAX_LSP_SERVERS {
                staged.refusals.push(format!(
                    "{}: LSP refused: more than {MAX_LSP_SERVERS} language servers configured",
                    path.display()
                ));
            } else {
                staged
                    .servers
                    .retain(|existing| existing.language_id != spec.language_id);
                staged.servers.push(spec);
            }
        }
        Err(reason) => {
            staged
                .refusals
                .push(format!("{}: {reason}", path.display()));
        }
    }
}

fn parse_lsp_assignment(
    trimmed: &str,
    path: &Path,
    staged: &mut StagedLspSection,
    stanza: &mut LspStanzaState,
) {
    let Some((k, v)) = trimmed.split_once('=') else {
        staged.refusals.push(format!(
            "{}: LSP refused: malformed [lsp] line",
            path.display()
        ));
        return;
    };
    let (k, v) = (k.trim(), v.trim());
    if stanza.seen.mark_if_consumed(k) == Some(true) {
        staged.refusals.push(format!(
            "{}: LSP refused: duplicate [lsp] key {k:?}",
            path.display()
        ));
        return;
    }
    match k {
        "language_id" => {
            if let Some(parsed) = parse_quoted_str(v) {
                stanza.lang = Some(parsed);
            } else {
                stanza.lang = Some(String::new());
                staged.refusals.push(format!(
                    "{}: LSP refused: malformed language_id string",
                    path.display()
                ));
            }
        }
        "command" => {
            stanza.cmd = parse_quoted_str(v).or_else(|| Some(String::new()));
        }
        "args" => {
            if let Some(parsed) = parse_quoted_str_array(v) {
                stanza.args = parsed;
            } else {
                staged.refusals.push(format!(
                    "{}: LSP refused: malformed args array",
                    path.display()
                ));
            }
        }
        "transport" => {
            stanza.transport = parse_quoted_str(v).unwrap_or_else(|| v.to_owned());
        }
        "plugin" => {
            stanza.transport = String::from("plugin");
        }
        _ => {
            staged.refusals.push(format!(
                "{}: LSP refused: unknown [lsp] key {k:?}",
                path.display()
            ));
        }
    }
}

fn extract_lsp_sections(
    text: &str,
    source: ConfigSourceLayer,
    path: &Path,
) -> (String, StagedLspSection) {
    let mut staged = StagedLspSection::default();
    let mut core_lines = Vec::new();
    let mut stanza = LspStanzaState::default();

    for raw_line in text.lines() {
        let trimmed = strip_toml_comment(raw_line).trim();
        if let Some(header) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let header = header.trim();
            if header == "lsp" || header.starts_with("lsp.") {
                flush_lsp_table(&mut staged, source, path, &mut stanza);
                let lang = header
                    .strip_prefix("lsp.")
                    .unwrap_or("markdown")
                    .trim()
                    .to_owned();
                stanza.lang = Some(lang);
                core_lines.push(String::new());
                continue;
            }
            if stanza.lang.is_some() {
                flush_lsp_table(&mut staged, source, path, &mut stanza);
            }
        }
        if stanza.lang.is_some() {
            if !trimmed.is_empty() {
                parse_lsp_assignment(trimmed, path, &mut staged, &mut stanza);
            }
            core_lines.push(String::new());
        } else {
            core_lines.push(raw_line.to_owned());
        }
    }
    flush_lsp_table(&mut staged, source, path, &mut stanza);
    (core_lines.join("\n"), staged)
}

/// Extract the app-owned setting while preserving core layer validation.
/// Only exact quoted values enable Gemini; unsupported values select stub.
fn extract_image_provider(text: &str) -> (String, Option<ProviderSelection>) {
    let mut section = "";
    let mut provider = None;
    let mut duplicate = false;
    let mut lines = Vec::new();
    for raw in text.lines() {
        let line = strip_toml_comment(raw).trim();
        if line.starts_with('[') {
            section = line;
            if section == "[image_generation]" {
                lines.push("");
                continue;
            }
        }
        if let Some((key, value)) = line.split_once('=') {
            if (section.is_empty() && key.trim() == "image_generation.provider")
                || (section == "[image_generation]" && key.trim() == "provider")
            {
                duplicate |= provider.is_some();
                provider = Some(if !duplicate && value.trim() == "\"gemini\"" {
                    ProviderSelection::Gemini
                } else {
                    ProviderSelection::Stub
                });
                lines.push("");
                continue;
            }
        }
        // Unknown fields in this table must reject the layer, rather than be
        // interpreted as top-level core settings or keybindings.
        if section == "[image_generation]" && !line.is_empty() {
            lines.push("[invalid_image_generation_setting]");
        } else {
            lines.push(raw);
        }
    }
    (lines.join("\n"), provider)
}

fn load_one(loaded: &mut LoadedConfig, source: ConfigSourceLayer, path: &Path) -> bool {
    match read_bounded(path) {
        ReadOutcome::Missing => false,
        ReadOutcome::Failed(why) => {
            loaded.problems.push(format!("{}: {why}", path.display()));
            true
        }
        ReadOutcome::Text(text) => {
            let (image_text, image_provider) = extract_image_provider(&text);
            let (core_text, staged) = extract_lsp_sections(&image_text, source, path);
            if staged.saw_workspace_table {
                loaded.lsp_servers.clear();
            }
            loaded.lsp_refusals.extend(staged.refusals.iter().cloned());
            match parse_config_layer(&core_text) {
                Ok(layer) => {
                    loaded.layers.push((source, layer));
                    loaded.image_providers.push(image_provider);
                    loaded.sources.push(path.to_path_buf());
                    if source == ConfigSourceLayer::User && staged.refusals.is_empty() {
                        for spec in staged.servers {
                            if loaded.lsp_servers.len() >= MAX_LSP_SERVERS {
                                loaded.lsp_refusals.push(format!(
                                    "{}: LSP refused: more than {MAX_LSP_SERVERS} language servers configured",
                                    path.display()
                                ));
                            } else {
                                loaded
                                    .lsp_servers
                                    .retain(|existing| existing.language_id != spec.language_id);
                                loaded.lsp_servers.push(spec);
                            }
                        }
                    }
                }
                Err(error) => loaded
                    .problems
                    .push(format!("{}: {error:?}", path.display())),
            }
            true
        }
    }
}

/// Loads the user layer (first existing candidate) then the workspace layer.
#[must_use]
pub fn load_config_layers(env: &ConfigEnv, workspace_root: Option<&Path>) -> LoadedConfig {
    let mut loaded = LoadedConfig::default();
    for candidate in user_config_candidates(env) {
        if load_one(&mut loaded, ConfigSourceLayer::User, &candidate) {
            break;
        }
    }
    if let Some(root) = workspace_root {
        load_one(
            &mut loaded,
            ConfigSourceLayer::Workspace,
            &workspace_config_path(root),
        );
    }
    loaded
}

/// Resolved configuration for an open, with everything to report.
#[derive(Debug)]
pub struct OpenConfig {
    /// Resolved manager (safe defaults when nothing valid loaded).
    pub manager: editxr_core::ConfigManager,
    /// Load and validation problems; none of them aborted the open.
    pub problems: Vec<String>,
    /// Files that contributed a layer.
    pub sources: Vec<PathBuf>,
    /// Validated user-layer LSP server configurations (R935-LSP-01).
    pub lsp_servers: Vec<LspServerSpec>,
    /// Refusal diagnostics for invalid or workspace-layer LSP server entries (R935-LSP-01).
    pub lsp_refusals: Vec<String>,
}

thread_local! {
    // Startup loads and constructs the editor on the same thread. A consumed
    // snapshot cannot enable a later editor, or leak into a parallel test.
    static LAST_OPEN_IMAGE_PROVIDER: std::cell::Cell<ProviderSelection> =
        const { std::cell::Cell::new(ProviderSelection::Stub) };
}

pub(crate) fn take_last_open_image_provider() -> ProviderSelection {
    LAST_OPEN_IMAGE_PROVIDER.with(|value| value.replace(ProviderSelection::Stub))
}

static LAST_OPEN_LSP_SNAPSHOT: std::sync::Mutex<Option<(Vec<LspServerSpec>, Vec<String>)>> =
    std::sync::Mutex::new(None);

/// Takes the LSP configuration snapshot resolved by the most recent [`load_open_configuration`] call.
pub(crate) fn take_last_open_lsp_snapshot() -> Option<(Vec<LspServerSpec>, Vec<String>)> {
    LAST_OPEN_LSP_SNAPSHOT
        .lock()
        .ok()
        .and_then(|mut guard| guard.take())
}

/// Loads files and resolves them under the trust tier chosen on the CLI.
///
/// A merged result that fails validation falls back to safe defaults and is
/// reported (F-032-STA-01); it is never partially activated.
#[must_use]
pub fn load_open_configuration(
    options: &crate::cli::OpenOptions,
    trust: editxr_core::WorkspaceTrust,
    env: &ConfigEnv,
) -> OpenConfig {
    let root = options.workspace_root.clone().or_else(|| {
        options
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| Some(PathBuf::from(".")))
    });
    let loaded = load_config_layers(env, root.as_deref());
    let mut accepted = Vec::new();
    let mut sources = Vec::new();
    let mut problems = loaded.problems;
    let mut user_layer_accepted = false;
    let mut image_provider = ProviderSelection::Stub;
    let mut manager = editxr_core::ConfigManager::new();
    // Validate each layer before activation. A rejected workspace layer must
    // not erase the already validated user layer (F-032-STA-01).
    for ((layer, path), provider) in loaded
        .layers
        .into_iter()
        .zip(loaded.sources)
        .zip(loaded.image_providers)
    {
        let is_user = layer.0 == ConfigSourceLayer::User;
        let mut candidate = accepted.clone();
        candidate.push(layer);
        match crate::cli::resolve_open_configuration(options, trust, &candidate) {
            Ok(resolved) => {
                accepted = candidate;
                manager = resolved;
                sources.push(path);
                if is_user || trust == editxr_core::WorkspaceTrust::Trusted {
                    if let Some(provider) = provider {
                        image_provider = provider;
                    }
                }
                if is_user {
                    user_layer_accepted = true;
                }
            }
            Err(error) => problems.push(format!(
                "{}: merged configuration rejected: {error:?}",
                path.display()
            )),
        }
    }
    let lsp_servers = if user_layer_accepted {
        loaded.lsp_servers
    } else {
        Vec::new()
    };
    let lsp_refusals = loaded.lsp_refusals;
    if let Ok(mut guard) = LAST_OPEN_LSP_SNAPSHOT.lock() {
        *guard = Some((lsp_servers.clone(), lsp_refusals.clone()));
    }
    LAST_OPEN_IMAGE_PROVIDER.with(|value| value.set(image_provider));
    OpenConfig {
        manager,
        problems,
        sources,
        lsp_servers,
        lsp_refusals,
    }
}
