//! Version and Migration Compatibility (F-051, P2-02).
//!
//! Enforces:
//! - F-051-UBI-01: Canonical source, workspace identity, capability policy, revision checks,
//!   and single-writer reducer invariants are preserved across schema migrations.
//! - F-051-UNW-01: If schema migration or version negotiation cannot complete, the system
//!   preserves the last valid canonical document state and reports the failure without partial mutation.
//! - P2-02 Upgrade/migration policy:
//!   - Config schema migration.
//!   - Recovery journal schema migration.
//!   - Protocol client version compatibility.
//!   - Preservation of stable block IDs across upgrades.

use std::collections::HashSet;

/// Two-component semantic schema version identifier (major.minor).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SchemaVersion {
    /// Major version (breaking changes).
    pub major: u32,
    /// Minor version (backward-compatible additions).
    pub minor: u32,
}

impl SchemaVersion {
    /// Creates a new schema version.
    #[must_use]
    pub const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }
}

impl std::fmt::Display for SchemaVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Active supported configuration schema version.
pub const CURRENT_CONFIG_SCHEMA_VERSION: SchemaVersion = SchemaVersion::new(1, 0);
/// Active supported recovery journal schema version.
pub const CURRENT_RECOVERY_SCHEMA_VERSION: SchemaVersion = SchemaVersion::new(1, 0);
/// Active supported protocol schema version.
pub const CURRENT_PROTOCOL_VERSION: SchemaVersion = SchemaVersion::new(1, 0);

/// Compatibility status evaluated for an external or legacy artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatibilityStatus {
    /// Fully compatible, exact current version.
    Current,
    /// Older version that can be migrated cleanly to current version.
    Migratable {
        /// Version of the incoming artifact.
        from: SchemaVersion,
        /// Target current version.
        to: SchemaVersion,
    },
    /// Unsupported or incompatible version that cannot be safely loaded.
    Incompatible {
        /// Version observed.
        version: SchemaVersion,
        /// Reason why migration cannot proceed.
        reason: String,
    },
}

/// Errors originating during version evaluation or schema migration (F-051-UNW-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationError {
    /// Schema version is incompatible or unsupported.
    IncompatibleVersion {
        /// String representation of version.
        version: String,
        /// Diagnostic reason.
        reason: String,
    },
    /// Migration failed during data transformation.
    TransformationFailed {
        /// Subsystem being migrated (e.g. "config", "recovery").
        subsystem: String,
        /// Detailed failure context.
        details: String,
    },
    /// Stable block IDs were lost or altered during upgrade (violating block identity invariant).
    BlockIdentityViolated {
        /// Description of the violation.
        details: String,
    },
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IncompatibleVersion { version, reason } => {
                write!(f, "incompatible schema version {version}: {reason}")
            }
            Self::TransformationFailed { subsystem, details } => {
                write!(f, "migration failed for {subsystem}: {details}")
            }
            Self::BlockIdentityViolated { details } => {
                write!(f, "block identity invariant violated: {details}")
            }
        }
    }
}

impl std::error::Error for MigrationError {}

/// Migration coordinator handling backward compatibility and upgrades (F-051).
#[derive(Debug, Default, Clone)]
pub struct MigrationCoordinator;

impl MigrationCoordinator {
    /// Creates a new migration coordinator.
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    /// Evaluates compatibility of a configuration schema version.
    #[must_use]
    pub fn check_config_version(&self, version: SchemaVersion) -> CompatibilityStatus {
        match version.cmp(&CURRENT_CONFIG_SCHEMA_VERSION) {
            std::cmp::Ordering::Equal => CompatibilityStatus::Current,
            std::cmp::Ordering::Less => CompatibilityStatus::Migratable {
                from: version,
                to: CURRENT_CONFIG_SCHEMA_VERSION,
            },
            std::cmp::Ordering::Greater => CompatibilityStatus::Incompatible {
                version,
                reason: format!(
                    "config schema version {version} is newer than supported version {CURRENT_CONFIG_SCHEMA_VERSION}"
                ),
            },
        }
    }

    /// Evaluates compatibility of a crash recovery journal schema version.
    #[must_use]
    pub fn check_recovery_version(&self, version: SchemaVersion) -> CompatibilityStatus {
        match version.cmp(&CURRENT_RECOVERY_SCHEMA_VERSION) {
            std::cmp::Ordering::Equal => CompatibilityStatus::Current,
            std::cmp::Ordering::Less => CompatibilityStatus::Migratable {
                from: version,
                to: CURRENT_RECOVERY_SCHEMA_VERSION,
            },
            std::cmp::Ordering::Greater => CompatibilityStatus::Incompatible {
                version,
                reason: format!(
                    "recovery journal version {version} exceeds supported version {CURRENT_RECOVERY_SCHEMA_VERSION}"
                ),
            },
        }
    }

    /// Evaluates protocol client compatibility (spec §19, §19A).
    #[must_use]
    pub fn check_protocol_client_version(&self, client_version_str: &str) -> CompatibilityStatus {
        let parts: Vec<&str> = client_version_str.split('.').collect();
        let malformed = || CompatibilityStatus::Incompatible {
            version: SchemaVersion::new(0, 0),
            reason: format!("malformed protocol version string: {client_version_str:?}"),
        };
        if parts.len() != 2
            || parts
                .iter()
                .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return malformed();
        }

        let (Ok(major), Ok(minor)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) else {
            return malformed();
        };
        let ver = SchemaVersion::new(major, minor);

        if ver.major == CURRENT_PROTOCOL_VERSION.major {
            if ver.minor == CURRENT_PROTOCOL_VERSION.minor {
                CompatibilityStatus::Current
            } else {
                CompatibilityStatus::Incompatible {
                    version: ver,
                    reason: format!(
                        "client protocol version {ver} has minor version higher than server {CURRENT_PROTOCOL_VERSION}"
                    ),
                }
            }
        } else {
            CompatibilityStatus::Incompatible {
                version: ver,
                reason: format!(
                    "client protocol major version {ver} is incompatible with server {CURRENT_PROTOCOL_VERSION}"
                ),
            }
        }
    }

    /// Migrates a legacy configuration payload to the current schema.
    ///
    /// # Errors
    ///
    /// Returns [`MigrationError`] if incoming version is unsupported or transformation fails.
    pub fn migrate_config(
        &self,
        raw_config: &str,
        from_version: SchemaVersion,
    ) -> Result<String, MigrationError> {
        match self.check_config_version(from_version) {
            CompatibilityStatus::Current => Ok(raw_config.to_string()),
            CompatibilityStatus::Migratable { .. } => {
                // Perform upgrade transformation: e.g. inject missing v1.0 defaults
                let mut migrated = raw_config.to_string();
                if !migrated.contains("tab_width") {
                    migrated.push_str("\ntab_width = 4\n");
                }
                if !migrated.contains("a2a_network_listener") {
                    migrated.push_str("a2a_network_listener = false\n");
                }
                Ok(migrated)
            }
            CompatibilityStatus::Incompatible { version, reason } => {
                Err(MigrationError::IncompatibleVersion {
                    version: version.to_string(),
                    reason,
                })
            }
        }
    }

    /// Validates that all stable block IDs are preserved without loss or alteration during upgrade.
    ///
    /// # Errors
    ///
    /// Returns [`MigrationError::BlockIdentityViolated`] if any block ID was dropped or renamed.
    pub fn validate_block_id_preservation(
        &self,
        original_ids: &[&str],
        upgraded_ids: &[&str],
    ) -> Result<(), MigrationError> {
        let orig_set: HashSet<&str> = original_ids.iter().copied().collect();
        let upgr_set: HashSet<&str> = upgraded_ids.iter().copied().collect();

        if orig_set != upgr_set {
            let missing: Vec<&str> = orig_set.difference(&upgr_set).copied().collect();
            let added: Vec<&str> = upgr_set.difference(&orig_set).copied().collect();
            return Err(MigrationError::BlockIdentityViolated {
                details: format!(
                    "stable block IDs mismatch after migration: missing={missing:?}, added={added:?}"
                ),
            });
        }

        Ok(())
    }
}
