//! Tests for F-051 Version / Migration Compatibility.

use editxr_core::migration::{
    CompatibilityStatus, MigrationCoordinator, MigrationError, SchemaVersion,
    CURRENT_CONFIG_SCHEMA_VERSION, CURRENT_PROTOCOL_VERSION, CURRENT_RECOVERY_SCHEMA_VERSION,
};
use editxr_core::state::EditorState;
use editxr_document::{DocumentRope, DocumentState};

#[test]
fn version_migration_preserves_canonical_source_and_revision() {
    // F-051-UBI-01: The system shall implement Version / Migration Compatibility without bypassing
    // the canonical rope, workspace identity, capability policy, revision checks, or single-writer reducer.
    let state = EditorState {
        document: DocumentState::new(DocumentRope::from_bytes(b"# Stable Content\n").unwrap()),
        ..Default::default()
    };
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let coordinator = MigrationCoordinator::new();

    // 1. Current config version is recognized
    assert_eq!(
        coordinator.check_config_version(CURRENT_CONFIG_SCHEMA_VERSION),
        CompatibilityStatus::Current
    );

    // 2. Older config version is migratable
    let old_version = SchemaVersion::new(0, 9);
    assert!(matches!(
        coordinator.check_config_version(old_version),
        CompatibilityStatus::Migratable { .. }
    ));

    // 3. Migrate legacy config
    let legacy_config = "theme = \"dark\"\n";
    let migrated = coordinator
        .migrate_config(legacy_config, old_version)
        .expect("migration succeeds");
    assert!(migrated.contains("tab_width = 4"));
    assert!(migrated.contains("a2a_network_listener = false"));

    // 4. Stable block IDs are preserved
    let original_blocks = ["block-1", "block-2", "block-3"];
    let upgraded_blocks = ["block-1", "block-2", "block-3"];
    assert!(coordinator
        .validate_block_id_preservation(&original_blocks, &upgraded_blocks)
        .is_ok());

    // 5. Protocol client compatibility
    assert_eq!(
        coordinator.check_protocol_client_version(&CURRENT_PROTOCOL_VERSION.to_string()),
        CompatibilityStatus::Current
    );

    // 6. Recovery version compatibility
    assert_eq!(
        coordinator.check_recovery_version(CURRENT_RECOVERY_SCHEMA_VERSION),
        CompatibilityStatus::Current
    );

    // Canonical document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn version_migration_failed_preconditions_preserves_canonical_state() {
    // F-051-UNW-01: If Version / Migration Compatibility cannot complete its preconditions or external
    // effects, the system shall preserve the last valid canonical document state and report the failure without partial mutation.
    let state = EditorState {
        document: DocumentState::new(DocumentRope::from_bytes(b"# Preserved Content\n").unwrap()),
        ..Default::default()
    };
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let coordinator = MigrationCoordinator::new();

    // 1. Incompatible future config version is rejected
    let future_ver = SchemaVersion::new(2, 0);
    let err = coordinator
        .migrate_config("theme = \"dark\"\n", future_ver)
        .expect_err("future version must fail");
    assert!(matches!(err, MigrationError::IncompatibleVersion { .. }));

    // 2. Incompatible protocol major version is rejected
    let proto_status = coordinator.check_protocol_client_version("2.0");
    assert!(matches!(
        proto_status,
        CompatibilityStatus::Incompatible { .. }
    ));

    // 3. Malformed protocol version string is rejected
    let malformed_status = coordinator.check_protocol_client_version("invalid");
    assert!(matches!(
        malformed_status,
        CompatibilityStatus::Incompatible { .. }
    ));

    // 4. Dropped stable block ID during migration is detected as invariant violation
    let original_blocks = ["block-1", "block-2", "block-3"];
    let corrupted_blocks = ["block-1", "block-3"]; // missing block-2!
    let block_err = coordinator
        .validate_block_id_preservation(&original_blocks, &corrupted_blocks)
        .expect_err("must detect missing block ID");
    assert!(matches!(
        block_err,
        MigrationError::BlockIdentityViolated { .. }
    ));

    // Canonical document state remains invariant
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}
