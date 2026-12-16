//! PSI-03: the effective profile is propose-only when either input is propose-only or the
//! effective mutation scope is `Deny`, whichever operand order is used. The scope controls pin the
//! behaviour of `ScopeRule::intersect` and `permits_path` on current main (PSI-01/02 move to row
//! r1092b). Virtual paths only: no filesystem access.

use std::path::{Path, PathBuf};

use editxr_ipc::permission::{AgentOperation, AgentPermissionProfile, ScopeRule};

const DOC: &str = "/virtual/work/doc.md";
const WS: &str = "/virtual/work";
const SIBLING: &str = "/virtual/work/sibling.md";
const FOREIGN: &str = "/virtual/other/foreign.md";

fn paths(list: &[&str]) -> Vec<PathBuf> {
    list.iter().map(PathBuf::from).collect()
}

fn permits(scope: &ScopeRule, target: &str) -> bool {
    scope.permits_path(Path::new(DOC), Path::new(WS), Path::new(target))
}

/// A hand-built profile that is not propose-only, with the given mutation scope.
fn open_profile(mutate_document: ScopeRule) -> AgentPermissionProfile {
    AgentPermissionProfile {
        read_document: ScopeRule::ActiveWorkspace,
        mutate_document,
        propose_transaction: true,
        navigate_human_ui: true,
        read_git: true,
        request_external_execution: true,
        propose_only: false,
    }
}

// traceability: untraced - r1092 (#415) PSI-03 effective propose-only derives from the intersected mutation scope on either side.
// mutant: M3 derive propose_only from the left input's mutation scope again in AgentPermissionProfile::intersect.
#[test]
fn psi_02_profile_denial_flags_are_order_independent() {
    let open = open_profile(ScopeRule::ActiveWorkspace);
    let denied = open_profile(ScopeRule::Deny);
    assert!(!open.propose_only && !denied.propose_only);

    let left_open = open.intersect(&denied);
    let right_open = denied.intersect(&open);
    for (name, effective) in [
        ("open ∩ denied", &left_open),
        ("denied ∩ open", &right_open),
    ] {
        assert_eq!(
            effective.mutate_document,
            ScopeRule::Deny,
            "{name}: mutation scope"
        );
        assert!(
            effective.propose_only,
            "{name}: a Deny mutation scope on either side makes the effective profile propose-only"
        );
        assert!(
            !effective.permits(
                AgentOperation::MutateDocument,
                Path::new(DOC),
                Path::new(WS),
                Path::new(DOC)
            ),
            "{name}: no direct mutation"
        );
    }
    assert_eq!(
        left_open, right_open,
        "the two operand orders give the same profile"
    );
}

// traceability: untraced - r1092 (#415) PSI-03 controls: propose-only flags and the other dimensions keep least-privilege behaviour.
// mutant: C drop `other.propose_only` from the propose_only derivation in AgentPermissionProfile::intersect.
#[test]
fn psi_03_controls_flags_and_other_dimensions_keep_least_privilege() {
    let open = open_profile(ScopeRule::ActiveWorkspace);
    let also_open = open_profile(ScopeRule::ActiveDocument);
    let both = open.intersect(&also_open);
    assert!(
        !both.propose_only,
        "two open profiles stay mutable: nothing denies"
    );
    assert_eq!(both.mutate_document, ScopeRule::ActiveDocument);
    assert!(both.permits(
        AgentOperation::MutateDocument,
        Path::new(DOC),
        Path::new(WS),
        Path::new(DOC)
    ));

    let mut flagged = open_profile(ScopeRule::ActiveWorkspace);
    flagged.propose_only = true;
    assert!(open.intersect(&flagged).propose_only, "right flag");
    assert!(flagged.intersect(&open).propose_only, "left flag");

    let mut narrow = open_profile(ScopeRule::ActiveWorkspace);
    narrow.read_git = false;
    narrow.navigate_human_ui = false;
    narrow.request_external_execution = false;
    narrow.propose_transaction = false;
    for effective in [open.intersect(&narrow), narrow.intersect(&open)] {
        assert!(!effective.read_git);
        assert!(!effective.navigate_human_ui);
        assert!(!effective.request_external_execution);
        assert!(!effective.propose_transaction);
        assert!(!effective.propose_only);
    }
}

// traceability: untraced - r1092 (#415) control pinning the ScopeBoundary and explicit-list behaviour already on main.
// mutant: A make ScopeRule::with_explicit_paths build Explicit for an ActiveWorkspace boundary, so the workspace limit is dropped.
#[test]
fn psi_control_current_explicit_and_scope_intersections_permit_only_what_both_permit() {
    let list = ScopeRule::Explicit(paths(&[DOC, SIBLING, FOREIGN]));
    for (name, scope) in [
        (
            "active document ∩ explicit",
            ScopeRule::ActiveDocument.intersect(&list),
        ),
        (
            "explicit ∩ active document",
            list.intersect(&ScopeRule::ActiveDocument),
        ),
    ] {
        assert!(
            permits(&scope, DOC),
            "{name}: the whitelisted active document"
        );
        assert!(!permits(&scope, SIBLING), "{name}: not the active document");
        assert!(!permits(&scope, FOREIGN), "{name}: not the active document");
    }
    for (name, scope) in [
        (
            "active workspace ∩ explicit",
            ScopeRule::ActiveWorkspace.intersect(&list),
        ),
        (
            "explicit ∩ active workspace",
            list.intersect(&ScopeRule::ActiveWorkspace),
        ),
    ] {
        assert!(permits(&scope, DOC), "{name}: in the workspace and listed");
        assert!(
            permits(&scope, SIBLING),
            "{name}: in the workspace and listed"
        );
        assert!(
            !permits(&scope, FOREIGN),
            "{name}: listed but outside the workspace"
        );
    }
    // An active document missing from the whitelist is not granted by either order.
    let without_doc = ScopeRule::Explicit(paths(&[SIBLING]));
    assert!(!permits(
        &ScopeRule::ActiveDocument.intersect(&without_doc),
        DOC
    ));
    assert!(!permits(
        &without_doc.intersect(&ScopeRule::ActiveDocument),
        DOC
    ));
    // Disjoint explicit lists, Deny, and an identical scope.
    let disjoint =
        ScopeRule::Explicit(paths(&[SIBLING])).intersect(&ScopeRule::Explicit(paths(&[DOC])));
    assert_eq!(disjoint, ScopeRule::Deny);
    assert_eq!(ScopeRule::Deny.intersect(&list), ScopeRule::Deny);
    assert_eq!(list.intersect(&ScopeRule::Deny), ScopeRule::Deny);
    assert_eq!(list.intersect(&list), list);
}

// traceability: untraced - r1092 (#415) control: ActiveDocument intersect ActiveWorkspace keeps its built-in value here.
// mutant: B make ScopeBoundary::intersect return ActiveWorkspace for an ActiveDocument operand. The row r1092b changes this pair on purpose together with its oracle.
#[test]
fn psi_control_active_document_intersect_active_workspace_is_unchanged_here() {
    assert_eq!(
        ScopeRule::ActiveDocument.intersect(&ScopeRule::ActiveWorkspace),
        ScopeRule::ActiveDocument
    );
    assert_eq!(
        ScopeRule::ActiveWorkspace.intersect(&ScopeRule::ActiveDocument),
        ScopeRule::ActiveDocument
    );
    assert_eq!(
        ScopeRule::ActiveWorkspace.intersect(&ScopeRule::ActiveWorkspace),
        ScopeRule::ActiveWorkspace
    );
}
