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

enum ExpectedRecoveryCompat {
    Migratable {
        from: SchemaVersion,
        to: SchemaVersion,
    },
    Current,
    Incompatible {
        version: SchemaVersion,
        current: SchemaVersion,
    },
}

fn validate_recovery_compat(
    actual: &CompatibilityStatus,
    expected: &ExpectedRecoveryCompat,
) -> Result<(), String> {
    match (actual, expected) {
        (
            CompatibilityStatus::Migratable { from, to },
            ExpectedRecoveryCompat::Migratable {
                from: want_from,
                to: want_to,
            },
        ) => {
            if from != want_from || to != want_to {
                return Err(format!(
                    "migratable bounds mismatch: got {from}->{to}, want {want_from}->{want_to}"
                ));
            }
            Ok(())
        }
        (CompatibilityStatus::Current, ExpectedRecoveryCompat::Current) => Ok(()),
        (
            CompatibilityStatus::Incompatible { version, reason },
            ExpectedRecoveryCompat::Incompatible {
                version: want_version,
                current,
            },
        ) => {
            if version != want_version {
                return Err(format!(
                    "incompatible version mismatch: got {version}, want {want_version}"
                ));
            }
            if reason.trim().is_empty() {
                return Err("incompatible reason must be non-empty".into());
            }
            let lower = reason.to_ascii_lowercase();
            if !lower.contains("recovery")
                || !reason.contains(&want_version.to_string())
                || !reason.contains(&current.to_string())
            {
                return Err(format!(
                    "incompatible reason is not recovery-specific for {want_version} vs {current}: {reason:?}"
                ));
            }
            Ok(())
        }
        (got, _) => Err(format!("unexpected compatibility variant: {got:?}")),
    }
}

// The `to` bound is pinned separately: the right `from` with a wrong `to` must fail.
fn assert_wrong_migratable_to_rejected(
    current: SchemaVersion,
    older_minor: SchemaVersion,
    newer_minor: SchemaVersion,
) {
    let wrong_migratable_to = CompatibilityStatus::Migratable {
        from: older_minor,
        to: newer_minor,
    };
    let diagnostic = validate_recovery_compat(
        &wrong_migratable_to,
        &ExpectedRecoveryCompat::Migratable {
            from: older_minor,
            to: current,
        },
    )
    .expect_err("validator must reject Migratable with mismatched to version");
    assert_eq!(
        diagnostic,
        format!(
            "migratable bounds mismatch: got {older_minor}->{newer_minor}, want {older_minor}->{current}"
        )
    );
}

fn assert_corrupted_recovery_results_rejected(
    current: SchemaVersion,
    older_minor: SchemaVersion,
    newer_minor: SchemaVersion,
) {
    let coordinator = MigrationCoordinator::new();
    let want_incompatible = ExpectedRecoveryCompat::Incompatible {
        version: newer_minor,
        current,
    };

    assert_eq!(
        validate_recovery_compat(
            &coordinator.check_recovery_version(newer_minor),
            &want_incompatible,
        ),
        Ok(())
    );

    let misclassified_migratable = CompatibilityStatus::Migratable {
        from: newer_minor,
        to: current,
    };
    let diagnostic = validate_recovery_compat(&misclassified_migratable, &want_incompatible)
        .expect_err("validator must reject future version misclassified as Migratable");
    assert!(
        diagnostic.starts_with("unexpected compatibility variant"),
        "{diagnostic}"
    );

    let wrong_rejected_version = CompatibilityStatus::Incompatible {
        version: current,
        reason: format!(
            "recovery journal version {newer_minor} exceeds supported version {current}"
        ),
    };
    let diagnostic = validate_recovery_compat(&wrong_rejected_version, &want_incompatible)
        .expect_err("validator must reject Incompatible carrying the wrong supplied version");
    assert!(
        diagnostic.starts_with("incompatible version mismatch"),
        "{diagnostic}"
    );

    let non_recovery_reason = CompatibilityStatus::Incompatible {
        version: newer_minor,
        reason: format!(
            "config schema version {newer_minor} is newer than supported version {current}"
        ),
    };
    let diagnostic = validate_recovery_compat(&non_recovery_reason, &want_incompatible)
        .expect_err("validator must reject Incompatible without a recovery-specific reason");
    assert!(
        diagnostic.starts_with("incompatible reason is not recovery-specific"),
        "{diagnostic}"
    );

    let empty_reason = CompatibilityStatus::Incompatible {
        version: newer_minor,
        reason: String::new(),
    };
    let diagnostic = validate_recovery_compat(&empty_reason, &want_incompatible)
        .expect_err("validator must reject Incompatible with an empty reason");
    assert!(
        diagnostic.starts_with("incompatible reason must be non-empty"),
        "{diagnostic}"
    );

    assert_eq!(
        validate_recovery_compat(
            &coordinator.check_recovery_version(older_minor),
            &ExpectedRecoveryCompat::Migratable {
                from: older_minor,
                to: current,
            },
        ),
        Ok(())
    );

    let wrong_migratable_from = CompatibilityStatus::Migratable {
        from: SchemaVersion::new(0, 0),
        to: current,
    };
    let diagnostic = validate_recovery_compat(
        &wrong_migratable_from,
        &ExpectedRecoveryCompat::Migratable {
            from: older_minor,
            to: current,
        },
    )
    .expect_err("validator must reject Migratable with mismatched from version");
    assert!(
        diagnostic.starts_with("migratable bounds mismatch"),
        "{diagnostic}"
    );

    assert_eq!(
        validate_recovery_compat(
            &coordinator.check_recovery_version(current),
            &ExpectedRecoveryCompat::Current,
        ),
        Ok(())
    );

    let current_as_migratable = CompatibilityStatus::Migratable {
        from: current,
        to: current,
    };
    let diagnostic =
        validate_recovery_compat(&current_as_migratable, &ExpectedRecoveryCompat::Current)
            .expect_err("validator must reject Current misclassified as Migratable");
    assert!(
        diagnostic.starts_with("unexpected compatibility variant"),
        "{diagnostic}"
    );
}

// traceability: untraced - #1350 CB-RECOVERY-VERSION-01 witness recovery schema compatibility boundaries for MigrationCoordinator::check_recovery_version.
// mutant: classify future recovery schema version 1.1 as Migratable instead of Incompatible (rejected by validate_recovery_compat).
#[test]
fn cb_recovery_version_compatibility_boundaries() {
    let coordinator = MigrationCoordinator::new();
    let current = CURRENT_RECOVERY_SCHEMA_VERSION;

    let zero = SchemaVersion::new(0, 0);
    let older_minor = if let Some(prev_minor) = current.minor.checked_sub(1) {
        SchemaVersion::new(current.major, prev_minor)
    } else {
        let prev_major = current
            .major
            .checked_sub(1)
            .expect("current major version must have a predecessor");
        SchemaVersion::new(prev_major, 9)
    };
    let newer_minor = SchemaVersion::new(
        current.major,
        current
            .minor
            .checked_add(1)
            .expect("current minor + 1 must not overflow"),
    );
    let newer_major = SchemaVersion::new(
        current
            .major
            .checked_add(1)
            .expect("current major + 1 must not overflow"),
        0,
    );
    let max_version = SchemaVersion::new(u32::MAX, u32::MAX);

    let older_cases = [zero, older_minor];
    for older in older_cases {
        let actual = coordinator.check_recovery_version(older);
        assert_eq!(
            validate_recovery_compat(
                &actual,
                &ExpectedRecoveryCompat::Migratable {
                    from: older,
                    to: current,
                },
            ),
            Ok(()),
            "older version {older} must be Migratable to {current}"
        );
    }

    let current_status = coordinator.check_recovery_version(current);
    assert_eq!(
        validate_recovery_compat(&current_status, &ExpectedRecoveryCompat::Current),
        Ok(()),
        "current version {current} must classify as Current"
    );

    let future_cases = [newer_minor, newer_major, max_version];
    for _round in 0..2 {
        for future in future_cases {
            let actual = coordinator.check_recovery_version(future);
            assert_eq!(
                validate_recovery_compat(
                    &actual,
                    &ExpectedRecoveryCompat::Incompatible {
                        version: future,
                        current,
                    },
                ),
                Ok(()),
                "future version {future} must classify as Incompatible"
            );
        }
    }

    // Repeated rejected calls must not alter subsequent current or older classifications.
    assert_eq!(
        validate_recovery_compat(
            &coordinator.check_recovery_version(current),
            &ExpectedRecoveryCompat::Current,
        ),
        Ok(())
    );
    for older in older_cases {
        assert_eq!(
            validate_recovery_compat(
                &coordinator.check_recovery_version(older),
                &ExpectedRecoveryCompat::Migratable {
                    from: older,
                    to: current,
                },
            ),
            Ok(())
        );
    }

    assert_corrupted_recovery_results_rejected(current, older_minor, newer_minor);
    assert_wrong_migratable_to_rejected(current, older_minor, newer_minor);
}
