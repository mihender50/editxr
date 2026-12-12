//! Regression tests for strict protocol version component parsing.

use editxr_core::migration::{CompatibilityStatus, MigrationCoordinator, SchemaVersion};

fn coordinator() -> MigrationCoordinator {
    MigrationCoordinator::new()
}

// traceability: untraced - protocol component validation hardening is explicitly excluded from the feature manifest (r1078-253)
#[test]
fn malformed_components_are_refused_instead_of_coerced_to_zero() {
    let malformed = [
        "1.bad",
        "1.",
        "1.-0",
        "1.+0",
        "1.4294967296",
        ".0",
        "bad.0",
        "1.١",
        "١.0",
        "4294967296.0",
        "1.0.0",
    ];

    for input in malformed {
        let status = coordinator().check_protocol_client_version(input);
        match status {
            CompatibilityStatus::Incompatible { reason, .. } => assert!(
                reason.contains("malformed protocol version string"),
                "{input:?} must be rejected as malformed, got reason {reason:?}"
            ),
            other => panic!("{input:?} must be malformed and incompatible, got {other:?}"),
        }
    }
}

// traceability: untraced - protocol component validation hardening is explicitly excluded from the feature manifest (r1078-253)
#[test]
fn valid_components_preserve_the_existing_compatibility_matrix() {
    let coordinator = coordinator();
    assert_eq!(
        coordinator.check_protocol_client_version("1.0"),
        CompatibilityStatus::Current
    );
    assert_eq!(
        coordinator.check_protocol_client_version("01.00"),
        CompatibilityStatus::Current
    );

    for (input, expected) in [
        ("2.0", SchemaVersion::new(2, 0)),
        ("1.1", SchemaVersion::new(1, 1)),
    ] {
        match coordinator.check_protocol_client_version(input) {
            CompatibilityStatus::Incompatible { version, reason } => {
                assert_eq!(version, expected, "{input:?} keeps its parsed components");
                assert!(
                    !reason.contains("malformed"),
                    "valid {input:?} is not malformed"
                );
            }
            other => panic!("valid but unsupported {input:?} must remain incompatible: {other:?}"),
        }
    }
}
