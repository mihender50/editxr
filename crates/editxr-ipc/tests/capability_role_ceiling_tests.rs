//! CRC-01..03: explicit capability masks narrow the declared role.

use editxr_ipc::capability::{AgentRole, CapabilityPolicy, EditorCapability};

const ROLES: [AgentRole; 4] = [
    AgentRole::Reviewer,
    AgentRole::ReadOnly,
    AgentRole::Editor,
    AgentRole::Admin,
];

const KNOWN_CAPABILITIES: [EditorCapability; 10] = [
    EditorCapability::READ_DOCUMENT,
    EditorCapability::READ_STRUCTURE,
    EditorCapability::READ_SELECTION,
    EditorCapability::NAVIGATE_EDITOR,
    EditorCapability::APPLY_TRANSACTION,
    EditorCapability::RELOAD_DOCUMENT,
    EditorCapability::READ_GIT_STATE,
    EditorCapability::READ_DIAGNOSTICS,
    EditorCapability::SUBSCRIBE_EVENTS,
    EditorCapability::PROPOSE_TRANSACTION,
];

// traceability: untraced - CRC-01/02 masks cannot grant capabilities absent from the declared role. (proposed F-023-EVT-01, F-023-UNW-01; no manifest mapping edited)
// mutant: M1 replace the role with the mask, or M3 union the role and mask.
#[test]
fn crc_01_explicit_masks_cannot_raise_role_ceiling() {
    let unknown = EditorCapability(1_u64 << 63);
    for role in ROLES {
        for mask in KNOWN_CAPABILITIES.into_iter().chain([
            EditorCapability(0),
            EditorCapability::ALL,
            unknown,
            EditorCapability(u64::MAX),
        ]) {
            let policy = CapabilityPolicy {
                role,
                explicit_mask: Some(mask),
                agent_mutations_stopped: false,
            };
            let expected = EditorCapability(role.capabilities().0 & mask.0);
            assert_eq!(policy.granted(), expected, "role={role:?} mask={mask:?}");
            for capability in KNOWN_CAPABILITIES.into_iter().chain([unknown]) {
                assert_eq!(
                    policy.allows(capability),
                    expected.contains(capability),
                    "role={role:?} mask={mask:?} capability={capability:?}"
                );
            }
            let mutation = policy.check_operation("document.apply_transaction");
            if expected.contains(EditorCapability::APPLY_TRANSACTION) {
                assert!(mutation.is_ok(), "authorized mutation denied: {role:?}");
            } else {
                assert_eq!(mutation.unwrap_err().code.code(), 1003);
            }
        }
    }
}

// traceability: untraced - CRC-02/03 preserve no-mask rights and masks that remove otherwise valid operations. (proposed F-023-EVT-01; no manifest mapping edited)
// mutant: M2 ignore the mask and return the role capabilities; M3 union instead of intersecting.
#[test]
fn crc_02_mask_still_restricts_allowed_roles() {
    for role in ROLES {
        for mask in [
            None,
            Some(EditorCapability(0)),
            Some(EditorCapability::READ_DOCUMENT),
            Some(EditorCapability::APPLY_TRANSACTION),
            Some(EditorCapability::PROPOSE_TRANSACTION),
        ] {
            let policy = CapabilityPolicy {
                role,
                explicit_mask: mask,
                agent_mutations_stopped: false,
            };
            let expected = EditorCapability(
                role.capabilities().0 & mask.map_or(u64::MAX, |capability| capability.0),
            );
            assert_eq!(policy.granted(), expected, "role={role:?} mask={mask:?}");
            for (operation, required) in [
                ("document.get_range", EditorCapability::READ_DOCUMENT),
                (
                    "document.apply_transaction",
                    EditorCapability::APPLY_TRANSACTION,
                ),
                ("proposal.submit", EditorCapability::PROPOSE_TRANSACTION),
            ] {
                let result = policy.check_operation(operation);
                if expected.contains(required) {
                    assert!(result.is_ok(), "operation={operation} role={role:?}");
                } else {
                    assert_eq!(result.unwrap_err().code.code(), 1003);
                }
            }
        }
    }
}

// traceability: untraced - CRC-03 preserves mutation aliases and emergency-stop error precedence. (proposed F-023-EVT-01, F-023-UNW-01; no manifest mapping edited)
// mutant: M1 replace the role with the mask or M3 union them, elevating an unstopped Reviewer.
#[test]
fn crc_03_stop_precedence_and_aliases_survive() {
    for role in ROLES {
        for mask in [
            None,
            Some(EditorCapability(0)),
            Some(EditorCapability::READ_DOCUMENT),
            Some(EditorCapability::ALL),
        ] {
            for stopped in [false, true] {
                let policy = CapabilityPolicy {
                    role,
                    explicit_mask: mask,
                    agent_mutations_stopped: stopped,
                };
                let expected = EditorCapability(
                    role.capabilities().0 & mask.map_or(u64::MAX, |capability| capability.0),
                );
                for operation in ["document.apply_transaction", "document_apply_transaction"] {
                    let result = policy.check_operation(operation);
                    if stopped {
                        assert_eq!(result.unwrap_err().code.code(), 1010);
                    } else if expected.contains(EditorCapability::APPLY_TRANSACTION) {
                        assert!(result.is_ok(), "operation={operation} role={role:?}");
                    } else {
                        assert_eq!(result.unwrap_err().code.code(), 1003);
                    }
                }
                for operation in ["document.get_range", "document_get_range"] {
                    let result = policy.check_operation(operation);
                    if expected.contains(EditorCapability::READ_DOCUMENT) {
                        assert!(result.is_ok(), "stopped reads remain allowed");
                    } else {
                        assert_eq!(result.unwrap_err().code.code(), 1003);
                    }
                }
            }
        }
    }
}

// traceability: untraced - CRC-01/02 literal oracle, independent of the intersection formula under test. (proposed F-023-EVT-01, F-023-UNW-01; no manifest mapping edited)
// mutant: M1 replace the role with the mask, or M3 union the role and mask.
#[test]
fn crc_01_literal_reviewer_and_readonly_never_gain_mutation_rights() {
    for role in [AgentRole::Reviewer, AgentRole::ReadOnly] {
        for mask in [EditorCapability::ALL, EditorCapability::APPLY_TRANSACTION] {
            let policy = CapabilityPolicy {
                role,
                explicit_mask: Some(mask),
                agent_mutations_stopped: false,
            };
            assert!(
                !policy
                    .granted()
                    .contains(EditorCapability::APPLY_TRANSACTION),
                "role={role:?} mask={mask:?}"
            );
            assert!(!policy.allows(EditorCapability::APPLY_TRANSACTION));
            assert_eq!(
                policy
                    .check_operation("document.apply_transaction")
                    .unwrap_err()
                    .code
                    .code(),
                1003
            );
        }
    }
    let editor_read_only = CapabilityPolicy {
        role: AgentRole::Editor,
        explicit_mask: Some(EditorCapability::READ_DOCUMENT),
        agent_mutations_stopped: false,
    };
    assert_eq!(editor_read_only.granted(), EditorCapability::READ_DOCUMENT);
    assert!(editor_read_only
        .check_operation("document.get_range")
        .is_ok());
    assert_eq!(
        editor_read_only
            .check_operation("document.apply_transaction")
            .unwrap_err()
            .code
            .code(),
        1003
    );
    let admin = CapabilityPolicy {
        role: AgentRole::Admin,
        explicit_mask: None,
        agent_mutations_stopped: false,
    };
    assert!(admin.check_operation("document.apply_transaction").is_ok());
}

// traceability: untraced - CRC-03 positive control: policies with no mask keep their role rights (passes on base and under every mutant). (proposed F-023-EVT-01; no manifest mapping edited)
#[test]
fn crc_00_unmasked_policies_keep_their_role_rights() {
    let policy = |role| CapabilityPolicy {
        role,
        explicit_mask: None,
        agent_mutations_stopped: false,
    };
    for role in [AgentRole::Editor, AgentRole::Admin] {
        assert!(policy(role)
            .check_operation("document.apply_transaction")
            .is_ok());
        assert!(policy(role).check_operation("document.get_range").is_ok());
    }
    for role in [AgentRole::Reviewer, AgentRole::ReadOnly] {
        assert!(policy(role).check_operation("document.get_range").is_ok());
        assert_eq!(
            policy(role)
                .check_operation("document.apply_transaction")
                .unwrap_err()
                .code
                .code(),
            1003
        );
    }
    assert!(policy(AgentRole::Reviewer)
        .check_operation("proposal.submit")
        .is_ok());
    let stopped = CapabilityPolicy {
        role: AgentRole::Admin,
        explicit_mask: None,
        agent_mutations_stopped: true,
    };
    assert_eq!(
        stopped
            .check_operation("document.apply_transaction")
            .unwrap_err()
            .code
            .code(),
        1010
    );
}
