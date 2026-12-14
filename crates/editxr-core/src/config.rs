//! Configuration and Keybindings (F-032).
//!
//! Enforces:
//! - F-032-UBI-01: Canonical source, revision, capability, and single-writer invariants preserved.
//! - F-032-UBI-02: Consistent user-visible state with current buffer revision and workspace identity.
//! - F-032-EVT-01: Validate configuration schema before activation.
//! - F-032-STA-01: Continue with last-known-good or safe defaults when config is invalid.
//! - F-032-UNW-01: Reject insecure network agent exposure without explicit high-risk policy enablement.

use std::collections::HashMap;

/// Visual theme setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    /// Standard dark mode theme.
    #[default]
    Dark,
    /// High-contrast light mode theme.
    Light,
    /// Accessibility high contrast mode.
    HighContrast,
}

impl Theme {
    /// Parses theme string case-insensitively.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            "high_contrast" | "high-contrast" => Some(Self::HighContrast),
            _ => None,
        }
    }
}

/// Agent network exposure mode (F-032-UNW-01).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AgentNetworkBinding {
    /// Local IPC only (Unix domain socket or Windows named pipe / 127.0.0.1 loopback).
    #[default]
    LocalLoopback,
    /// Remote network socket listening on non-loopback address (e.g. 0.0.0.0 or LAN IP).
    Remote(String),
}

/// Validated runtime editor configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    /// Active visual theme.
    pub theme: Theme,
    /// Keybindings: mapping from key chord (e.g. "ctrl+s") to action ID (e.g. "file.save").
    pub keybindings: HashMap<String, String>,
    /// Reverse mapping: action ID to key chord.
    pub action_to_key: HashMap<String, String>,
    /// Agent network binding mode.
    pub agent_binding: AgentNetworkBinding,
    /// High risk explicit policy flag allowing remote network agent exposure.
    pub allow_insecure_remote_agents: bool,
    /// Tab width in spaces.
    pub tab_width: u8,
    /// Auto-save interval in seconds (0 to disable).
    pub autosave_interval_secs: u32,
    /// A2A network listener status (F-045).
    pub a2a_network_listener: bool,
    /// Whether long lines wrap at the window edge (`true`) or are truncated with the caret kept in view (`false`, the default).
    pub soft_wrap: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut keybindings = HashMap::new();
        keybindings.insert("ctrl+s".to_string(), "file.save".to_string());
        keybindings.insert("ctrl+o".to_string(), "file.open".to_string());
        keybindings.insert("ctrl+q".to_string(), "file.quit".to_string());
        keybindings.insert("f1".to_string(), "help.doctor".to_string());
        keybindings.insert("ctrl+p".to_string(), "palette.open".to_string());

        let mut action_to_key = HashMap::new();
        for (k, v) in &keybindings {
            action_to_key.insert(v.clone(), k.clone());
        }

        Self {
            theme: Theme::Dark,
            keybindings,
            action_to_key,
            agent_binding: AgentNetworkBinding::LocalLoopback,
            allow_insecure_remote_agents: false,
            tab_width: 4,
            autosave_interval_secs: 0,
            a2a_network_listener: false,
            soft_wrap: false,
        }
    }
}

/// Config validation or schema error (F-032-EVT-01, F-032-STA-01, F-032-UNW-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// Field parsing or value error with exact field name.
    InvalidField {
        /// Name of the field.
        field: String,
        /// Description of the validation error.
        details: String,
    },
    /// Conflicting duplicate keybinding assigned to multiple actions.
    KeybindingConflict {
        /// The conflicting key chord.
        chord: String,
        /// Existing action mapped to this chord.
        existing_action: String,
        /// New action attempting to map to this chord.
        conflicting_action: String,
    },
    /// Insecure remote agent exposure rejected by policy (F-032-UNW-01).
    InsecureNetworkExposureRejected {
        /// The rejected network binding address.
        binding: String,
    },
}

/// Configuration manager holding active, last-known-good, and default config.
#[derive(Debug, Clone)]
pub struct ConfigManager {
    active: AppConfig,
    last_known_good: AppConfig,
    security_diagnostics: Vec<SecurityDiagnostic>,
}

impl Default for ConfigManager {
    fn default() -> Self {
        let def = AppConfig::default();
        Self {
            active: def.clone(),
            last_known_good: def,
            security_diagnostics: Vec::new(),
        }
    }
}

impl ConfigManager {
    /// Creates a new configuration manager with safe defaults (Scenario: No config defaults).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns reference to active configuration.
    #[must_use]
    pub fn active(&self) -> &AppConfig {
        &self.active
    }

    /// Validates and loads a configuration update.
    ///
    /// If invalid, records error and falls back to last-known-good configuration (F-032-STA-01).
    ///
    /// # Errors
    ///
    /// Returns `ConfigError` if validation fails.
    pub fn load_config(&mut self, proposed: AppConfig) -> Result<(), ConfigError> {
        Self::validate_config(&proposed)?;
        self.last_known_good = self.active.clone();
        self.active = proposed;
        Ok(())
    }

    /// Adds a custom keybinding (Scenario: Custom keybinding, Duplicate keybinding).
    ///
    /// # Errors
    ///
    /// Returns `ConfigError::KeybindingConflict` if chord is already bound to a different action.
    pub fn set_keybinding(&mut self, chord: &str, action: &str) -> Result<(), ConfigError> {
        let chord_norm = chord.trim().to_lowercase();
        if let Some(existing) = self.active.keybindings.get(&chord_norm) {
            if existing != action {
                return Err(ConfigError::KeybindingConflict {
                    chord: chord_norm,
                    existing_action: existing.clone(),
                    conflicting_action: action.to_string(),
                });
            }
        }
        self.active
            .keybindings
            .insert(chord_norm, action.to_string());
        self.active.action_to_key = rebuild_reverse_keybindings(&self.active.keybindings);
        Ok(())
    }

    /// Validates configuration schema, safety invariants, and constraints (F-032-EVT-01, F-032-UNW-01).
    ///
    /// # Errors
    ///
    /// Returns `ConfigError` if constraints are violated.
    pub fn validate_config(config: &AppConfig) -> Result<(), ConfigError> {
        if config.tab_width == 0 || config.tab_width > 16 {
            return Err(ConfigError::InvalidField {
                field: "tab_width".to_string(),
                details: "tab_width must be between 1 and 16".to_string(),
            });
        }

        // F-032-UNW-01: Insecure network agent exposure validation
        if let AgentNetworkBinding::Remote(addr) = &config.agent_binding {
            if !config.allow_insecure_remote_agents {
                return Err(ConfigError::InsecureNetworkExposureRejected {
                    binding: addr.clone(),
                });
            }
        }

        Ok(())
    }

    /// Returns reference to security diagnostics emitted during configuration resolution.
    #[must_use]
    pub fn security_diagnostics(&self) -> &[SecurityDiagnostic] {
        &self.security_diagnostics
    }

    /// Resolves configuration layers according to precedence and workspace trust, applying to active.
    ///
    /// # Errors
    ///
    /// Returns `ConfigError` if validation fails.
    pub fn resolve_and_apply(
        &mut self,
        layers: &[(ConfigSourceLayer, ConfigLayer)],
        workspace_id: Option<&str>,
        trust: WorkspaceTrust,
    ) -> Result<(), ConfigError> {
        let (resolved, diagnostics) = resolve_configuration(layers, workspace_id, trust)?;
        self.last_known_good = self.active.clone();
        self.active = resolved;
        self.security_diagnostics = diagnostics;
        Ok(())
    }
}

/// Workspace trust level (F-045).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkspaceTrust {
    /// Workspace settings are ignored until the user explicitly grants trust.
    #[default]
    Restricted,
    /// Benign workspace settings apply, but network exposure remains blocked.
    Default,
    /// Human-verified trusted repository or workspace.
    Trusted,
}

impl WorkspaceTrust {
    /// Stable name shown by the CLI and used in diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Restricted => "restricted",
            Self::Default => "default",
            Self::Trusted => "trusted",
        }
    }
}

/// Configuration source layer hierarchy in ascending precedence (F-045).
/// `BuiltinDefaults` < `System` < `User` < `Workspace` < `Environment` < `Cli`
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConfigSourceLayer {
    /// Base defaults built into editor binary.
    BuiltinDefaults = 0,
    /// System-wide /etc or machine configuration.
    System = 1,
    /// User global configuration (~/.config/editxr/config.toml).
    User = 2,
    /// Workspace-local repository configuration (.editxr/config.toml).
    Workspace = 3,
    /// Environment variables (EDITXR_*).
    Environment = 4,
    /// Explicit command line flags and arguments.
    Cli = 5,
}

/// Partial configuration layer to be resolved by precedence (F-045).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigLayer {
    /// Visual theme.
    pub theme: Option<Theme>,
    /// Tab width.
    pub tab_width: Option<u8>,
    /// Agent network binding.
    pub agent_binding: Option<AgentNetworkBinding>,
    /// High risk policy allowance for remote agents.
    pub allow_insecure_remote_agents: Option<bool>,
    /// Autosave interval.
    pub autosave_interval_secs: Option<u32>,
    /// A2A network listener toggle.
    pub a2a_network_listener: Option<bool>,
    /// Soft wrap of long lines.
    pub soft_wrap: Option<bool>,
    /// Additional or overridden keybindings.
    pub keybindings: HashMap<String, String>,
}

/// Security diagnostic emitted when unsafe settings are blocked or ignored (F-045).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityDiagnostic {
    /// Stable error code, e.g. "SEC-UNTRUSTED-A2A-IGNORED".
    pub code: String,
    /// ID of the workspace involved.
    pub workspace_id: String,
    /// The configuration key that was ignored.
    pub ignored_setting: String,
    /// Human-readable description of why it was ignored.
    pub message: String,
}

/// Resolves configuration layers in strict normative precedence order:
/// `BuiltinDefaults` < `System` < `User` < `Workspace` < `Environment` < `Cli`
///
/// Enforces Workspace Trust boundaries (F-045):
/// Restricted workspace layers cannot change any setting. Default workspace layers
/// can change benign settings but cannot enable network exposure. Only trusted
/// workspace layers may request network exposure, subject to schema validation.
///
/// # Errors
///
/// Returns `ConfigError` if any validated field in the final merged config fails schema constraints.
pub fn resolve_configuration(
    layers: &[(ConfigSourceLayer, ConfigLayer)],
    workspace_id: Option<&str>,
    trust: WorkspaceTrust,
) -> Result<(AppConfig, Vec<SecurityDiagnostic>), ConfigError> {
    let mut sorted_layers = layers.to_vec();
    sorted_layers.sort_by_key(|(layer_type, _)| *layer_type);

    let mut config = AppConfig::default();
    let mut diagnostics = Vec::new();
    let ws_id = workspace_id.unwrap_or("unknown-workspace");

    for (layer_type, layer) in sorted_layers {
        if layer_type == ConfigSourceLayer::Workspace && trust == WorkspaceTrust::Restricted {
            diagnostics.extend(restricted_setting_diagnostics(&layer, ws_id));
        }
        if layer_type != ConfigSourceLayer::Workspace || trust != WorkspaceTrust::Restricted {
            if let Some(theme) = layer.theme {
                config.theme = theme;
            }
            if let Some(tab_width) = layer.tab_width {
                config.tab_width = tab_width;
            }
            if let Some(autosave) = layer.autosave_interval_secs {
                config.autosave_interval_secs = autosave;
            }
            if let Some(soft_wrap) = layer.soft_wrap {
                config.soft_wrap = soft_wrap;
            }
            for (chord, action) in layer.keybindings {
                config.keybindings.insert(chord, action);
            }
        }

        // Workspace trust security boundaries:
        if layer_type == ConfigSourceLayer::Workspace && trust != WorkspaceTrust::Trusted {
            let tier = if trust == WorkspaceTrust::Restricted {
                "Restricted"
            } else {
                "Default"
            };
            if let Some(a2a) = layer.a2a_network_listener {
                if a2a {
                    diagnostics.push(SecurityDiagnostic {
                        code: "SEC-UNTRUSTED-A2A-IGNORED".to_string(),
                        workspace_id: ws_id.to_string(),
                        ignored_setting: "a2a_network_listener".to_string(),
                        message: format!(
                            "{tier} workspace '{ws_id}' attempted to enable network A2A listener; setting was ignored"
                        ),
                    });
                }
            }
            if let Some(allow_remote) = layer.allow_insecure_remote_agents {
                if allow_remote {
                    diagnostics.push(SecurityDiagnostic {
                        code: "SEC-UNTRUSTED-REMOTE-AGENTS-IGNORED".to_string(),
                        workspace_id: ws_id.to_string(),
                        ignored_setting: "allow_insecure_remote_agents".to_string(),
                        message: format!(
                            "{tier} workspace '{ws_id}' attempted to enable allow_insecure_remote_agents; setting was ignored"
                        ),
                    });
                }
            }
            if let Some(AgentNetworkBinding::Remote(addr)) = &layer.agent_binding {
                diagnostics.push(SecurityDiagnostic {
                    code: "SEC-UNTRUSTED-REMOTE-BINDING-IGNORED".to_string(),
                    workspace_id: ws_id.to_string(),
                    ignored_setting: "agent_binding".to_string(),
                    message: format!(
                        "{tier} workspace '{ws_id}' attempted to bind agent to remote socket '{addr}'; setting was ignored"
                    ),
                });
            }
        } else {
            // Trusted workspace or non-workspace layer
            if let Some(a2a) = layer.a2a_network_listener {
                config.a2a_network_listener = a2a;
            }
            if let Some(allow_remote) = layer.allow_insecure_remote_agents {
                config.allow_insecure_remote_agents = allow_remote;
            }
            if let Some(binding) = layer.agent_binding {
                config.agent_binding = binding;
            }
        }
    }

    ConfigManager::validate_config(&config)?;
    config.action_to_key = rebuild_reverse_keybindings(&config.keybindings);
    Ok((config, diagnostics))
}

/// One diagnostic per setting category a Restricted workspace layer tried to set, independent of the number of keybindings in the
/// untrusted layer (bounded at five here).
fn restricted_setting_diagnostics(layer: &ConfigLayer, ws_id: &str) -> Vec<SecurityDiagnostic> {
    [
        ("theme", layer.theme.is_some()),
        ("tab_width", layer.tab_width.is_some()),
        ("soft_wrap", layer.soft_wrap.is_some()),
        (
            "autosave_interval_secs",
            layer.autosave_interval_secs.is_some(),
        ),
        ("keybindings", !layer.keybindings.is_empty()),
    ]
    .into_iter()
    .filter(|(_, present)| *present)
    .map(|(setting, _)| SecurityDiagnostic {
        code: "SEC-RESTRICTED-WORKSPACE-SETTING-IGNORED".to_string(),
        workspace_id: ws_id.to_string(),
        ignored_setting: setting.to_string(),
        message: format!("Restricted workspace '{ws_id}' setting '{setting}' was ignored"),
    })
    .collect()
}

// Reverse representatives come only from surviving chords, in Rust String order.
fn rebuild_reverse_keybindings(keybindings: &HashMap<String, String>) -> HashMap<String, String> {
    let mut reverse: HashMap<String, String> = HashMap::new();
    for (chord, action) in keybindings {
        reverse
            .entry(action.clone())
            .and_modify(|representative| {
                if chord.as_str() < representative.as_str() {
                    representative.clone_from(chord);
                }
            })
            .or_insert_with(|| chord.clone());
    }
    reverse
}
