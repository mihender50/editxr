//! BPT-01..03: built-in policy updates preserve the editor's previous ceiling.
//! Owned in-memory service and virtual paths only; no transport or live policy wiring.

use std::path::Path;
use std::sync::{Arc, RwLock};

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, EditOp};
use editxr_ipc::permission::{
    AgentOperation, AgentPermissionProfile, CapabilityIntersection, PermissionEngine, ScopeRule,
};
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};

fn fixture() -> (
    PermissionEngine<InMemoryControlService>,
    Arc<RwLock<InMemoryControlService>>,
) {
    let service = Arc::new(RwLock::new(InMemoryControlService::new(
        "# Policy\n\nOriginal.\n",
        Some("bpt-workspace".into()),
    )));
    let engine = PermissionEngine::new(
        "/virtual/work/doc.md",
        "/virtual/work",
        Arc::clone(&service),
    );
    (engine, service)
}

fn permissive_layers(policy: AgentPermissionProfile) -> CapabilityIntersection {
    CapabilityIntersection::new(
        policy,
        AgentPermissionProfile::admin(),
        AgentPermissionProfile::admin(),
    )
}

fn insertion() -> EditOp {
    EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Allowed: ".into(),
    }
}

// traceability: F-023-EVT-01 - orchestration delegation cannot widen an active-document ceiling.
// mutant: ScopeRule::intersect discards an explicit delegation when combined with ActiveDocument.
#[test]
fn delegated_explicit_scope_must_include_the_active_document() {
    let (mut engine, service) = fixture();
    let active = engine.active_document.clone();
    let sibling = Path::new("/virtual/work/other.md").to_path_buf();
    let before = service.read().unwrap().document_source().unwrap();
    let mut editor = AgentPermissionProfile::editor();
    editor.read_document = ScopeRule::ActiveDocument;
    editor.mutate_document = ScopeRule::ActiveDocument;
    let mut delegation = AgentPermissionProfile::admin();
    delegation.read_document = ScopeRule::Explicit(vec![sibling.clone()]);
    delegation.mutate_document = ScopeRule::Explicit(vec![sibling]);
    let mut layers = permissive_layers(editor.clone());
    layers.orchestrator_delegation = Some(delegation.clone());
    engine.register_agent("delegated", layers);

    for operation in [
        AgentOperation::ReadDocument,
        AgentOperation::MutateDocument,
        AgentOperation::ProposeTransaction,
    ] {
        assert!(
            engine.authorize("delegated", operation, &active).is_err(),
            "delegation excludes the active document: {operation:?}"
        );
    }
    assert!(engine
        .apply_mutation(
            "delegated",
            &active,
            BufferRevision::INITIAL,
            vec![insertion()],
        )
        .is_err());
    assert_eq!(service.read().unwrap().document_source().unwrap(), before);

    delegation.read_document = ScopeRule::Explicit(vec![active.clone()]);
    delegation.mutate_document = ScopeRule::Explicit(vec![active.clone()]);
    let mut allowed = permissive_layers(editor);
    allowed.orchestrator_delegation = Some(delegation);
    engine.register_agent("allowed", allowed);
    assert!(engine
        .authorize("allowed", AgentOperation::MutateDocument, &active)
        .is_ok());
    assert!(engine
        .authorize("allowed", AgentOperation::ProposeTransaction, &active)
        .is_ok());
}

// traceability: F-023-UBI-02 - mid-session explicit policy cannot admit another workspace.
// mutant: ScopeRule::intersect drops ActiveWorkspace when the requested scope is Explicit.
#[test]
fn tightening_to_explicit_paths_retains_the_original_workspace_boundary() {
    let (mut engine, service) = fixture();
    let active = engine.active_document.clone();
    let foreign = Path::new("/virtual/other/doc.md").to_path_buf();
    let before = service.read().unwrap().document_source().unwrap();
    engine.register_agent(
        "editor",
        permissive_layers(AgentPermissionProfile::editor()),
    );
    assert!(engine
        .authorize("editor", AgentOperation::MutateDocument, &active)
        .is_ok());
    assert!(engine
        .authorize("editor", AgentOperation::MutateDocument, &foreign)
        .is_err());

    let mut requested = AgentPermissionProfile::editor();
    requested.read_document = ScopeRule::Explicit(vec![active.clone(), foreign.clone()]);
    requested.mutate_document = ScopeRule::Explicit(vec![active.clone(), foreign.clone()]);
    engine.tighten_policy("editor", &requested);
    for operation in [
        AgentOperation::ReadDocument,
        AgentOperation::MutateDocument,
        AgentOperation::ProposeTransaction,
    ] {
        assert!(
            engine.authorize("editor", operation, &foreign).is_err(),
            "tightening must retain workspace boundary: {operation:?}"
        );
        assert!(engine.authorize("editor", operation, &active).is_ok());
    }
    assert!(engine
        .apply_mutation(
            "editor",
            &foreign,
            BufferRevision::INITIAL,
            vec![insertion()],
        )
        .is_err());
    assert_eq!(service.read().unwrap().document_source().unwrap(), before);
}

fn assert_observer_ceiling(
    engine: &mut PermissionEngine<InMemoryControlService>,
    service: &Arc<RwLock<InMemoryControlService>>,
    active: &Path,
    before: &(String, u64, String),
) {
    let observed: Vec<_> = [
        AgentOperation::MutateDocument,
        AgentOperation::NavigateUi,
        AgentOperation::ReadGit,
    ]
    .map(|operation| {
        engine
            .authorize("demoted", operation, active)
            .map_err(|error| error.code.code())
    })
    .into();
    assert_eq!(
        observed,
        vec![Err(ApplicationErrorCode::CapabilityDenied.code()); 3],
        "a broader update restored a revoked right"
    );
    assert_eq!(
        engine.effective_profile("demoted"),
        AgentPermissionProfile {
            read_document: ScopeRule::ActiveDocumentAndWorkspace,
            ..AgentPermissionProfile::observer()
        }
    );
    assert_eq!(engine.query_editor_info("demoted").unwrap().revision, 0);
    assert!(engine
        .authorize(
            "demoted",
            AgentOperation::ReadDocument,
            Path::new("/virtual/work/other.md")
        )
        .is_err());
    let denied = engine
        .apply_mutation(
            "demoted",
            active,
            BufferRevision::INITIAL,
            vec![insertion()],
        )
        .unwrap_err();
    assert_eq!(
        denied.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert_eq!(&service.read().unwrap().document_source().unwrap(), before);
}

// traceability: untraced - BPT-01 least-privilege regression for F-023; protected mapping is deferred (EX-415).
// mutant: M1 restore outright replacement assignment in PermissionEngine::tighten_policy so a broader built-in update regrants revoked rights.
#[test]
fn bpt_01_repeated_builtin_tightening_never_regrants() {
    let (mut engine, service) = fixture();
    let active = engine.active_document.clone();
    engine.register_agent(
        "demoted",
        permissive_layers(AgentPermissionProfile::editor()),
    );
    engine.register_agent(
        "admin_demoted",
        permissive_layers(AgentPermissionProfile::admin()),
    );
    engine.register_agent(
        "independent",
        permissive_layers(AgentPermissionProfile::editor()),
    );
    let before = service.read().unwrap().document_source().unwrap();

    engine.tighten_policy("demoted", &AgentPermissionProfile::observer());
    assert_observer_ceiling(&mut engine, &service, &active, &before);

    for requested in [
        AgentPermissionProfile::observer(),
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::admin(),
    ] {
        engine.tighten_policy("demoted", &requested);
        assert_observer_ceiling(&mut engine, &service, &active, &before);
    }

    // Admin -> Editor -> Admin keeps external execution revoked while retaining Editor rights.
    engine.tighten_policy("admin_demoted", &AgentPermissionProfile::editor());
    assert!(
        !engine
            .effective_profile("admin_demoted")
            .request_external_execution
    );
    engine.tighten_policy("admin_demoted", &AgentPermissionProfile::admin());
    assert_eq!(
        engine.effective_profile("admin_demoted"),
        AgentPermissionProfile::editor()
    );
    assert!(engine
        .authorize("admin_demoted", AgentOperation::MutateDocument, &active)
        .is_ok());

    // A valid independent writer disproves a blanket-denial implementation.
    let changed = engine
        .apply_mutation(
            "independent",
            &active,
            BufferRevision::INITIAL,
            vec![insertion()],
        )
        .unwrap();
    assert_eq!(changed.revision, 1);
    assert_eq!(
        service.read().unwrap().document_source().unwrap().0,
        "Allowed: # Policy\n\nOriginal.\n"
    );
}

// traceability: untraced - BPT-02 tightens only the addressed editor ceiling without changing layered authority (EX-415).
// mutant: M3 apply tighten_policy narrowing across every registered intersection rather than only the addressed agent_id.
#[test]
fn bpt_02_tightening_changes_only_one_editor_layer() {
    let (mut engine, service) = fixture();
    let active = engine.active_document.clone();
    let sibling = Path::new("/virtual/work/other.md");

    // Multi-layer fixture with restrictive transport (editor) and delegation (reviewer).
    let mut layered = CapabilityIntersection::new(
        AgentPermissionProfile::admin(),
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::admin(),
    );
    layered.orchestrator_delegation = Some(AgentPermissionProfile::reviewer());
    engine.register_agent("layered", layered);
    engine.register_agent("other", permissive_layers(AgentPermissionProfile::admin()));

    // Before user tightening, effective profile is constrained by reviewer delegation.
    assert_eq!(
        engine.effective_profile("layered"),
        AgentPermissionProfile::reviewer()
    );
    assert!(engine
        .authorize("layered", AgentOperation::ReadDocument, sibling)
        .is_ok());
    assert!(engine
        .authorize("layered", AgentOperation::ReadGit, &active)
        .is_ok());

    let context = (
        engine.active_document.clone(),
        engine.active_workspace.clone(),
    );
    let source = service.read().unwrap().document_source().unwrap();
    let info = service.read().unwrap().editor_info().unwrap();

    // Narrow user ceiling to Observer (ActiveDocument read, no navigate, no git);
    // combined with Editor transport and Reviewer delegation, read scope retains the workspace ceiling.
    let mut expected = engine.intersections.clone();
    let expected_observer = AgentPermissionProfile {
        read_document: ScopeRule::ActiveDocumentAndWorkspace,
        ..AgentPermissionProfile::observer()
    };
    expected.get_mut("layered").unwrap().user_editor_policy = expected_observer.clone();

    engine.tighten_policy("layered", &AgentPermissionProfile::observer());
    assert_eq!(engine.intersections, expected);
    assert_eq!(engine.effective_profile("layered"), expected_observer);
    assert!(engine
        .authorize("layered", AgentOperation::ReadDocument, sibling)
        .is_err());
    assert!(engine
        .authorize("layered", AgentOperation::ReadGit, &active)
        .is_err());

    // Subsequent broader requests (Reviewer, Editor, Admin) are idempotent on the stored user
    // ceiling and never touch transport, adapter, delegation, or other agents.
    for requested in [
        AgentPermissionProfile::observer(),
        AgentPermissionProfile::reviewer(),
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::admin(),
    ] {
        engine.tighten_policy("layered", &requested);
        assert_eq!(engine.intersections, expected);
        assert_eq!(engine.effective_profile("layered"), expected_observer);
    }

    assert_eq!(
        engine.effective_profile("other"),
        AgentPermissionProfile::admin()
    );
    assert_eq!((engine.active_document, engine.active_workspace), context);
    assert_eq!(service.read().unwrap().document_source().unwrap(), source);
    assert_eq!(service.read().unwrap().editor_info().unwrap(), info);
}

// traceability: untraced - BPT-03 preserves narrowing, unknown-id denial and explicit trusted replacement (EX-415).
// mutant: M2 make PermissionEngine::tighten_policy a no-op so initial Editor-to-Reviewer narrowing fails to demote.
#[test]
fn bpt_03_unknown_id_and_explicit_reregistration_controls() {
    let (mut engine, service) = fixture();
    let active = engine.active_document.clone();
    engine.register_agent("known", permissive_layers(AgentPermissionProfile::editor()));
    engine.tighten_policy("known", &AgentPermissionProfile::reviewer());
    assert_eq!(
        engine.effective_profile("known"),
        AgentPermissionProfile::reviewer()
    );
    assert!(engine
        .authorize("known", AgentOperation::MutateDocument, &active)
        .is_err());
    assert!(engine
        .authorize("known", AgentOperation::ProposeTransaction, &active)
        .is_ok());
    assert_eq!(engine.query_editor_info("known").unwrap().revision, 0);
    let proposed = engine
        .submit_proposal("known", &active, &[insertion()])
        .unwrap();
    assert!(proposed.starts_with("prop-known-"));

    let registered = engine.intersections.clone();
    engine.tighten_policy("unknown", &AgentPermissionProfile::admin());
    assert_eq!(engine.intersections, registered);
    for operation in [
        AgentOperation::ReadDocument,
        AgentOperation::MutateDocument,
        AgentOperation::ProposeTransaction,
        AgentOperation::NavigateUi,
        AgentOperation::ReadGit,
    ] {
        let denied = engine.authorize("unknown", operation, &active).unwrap_err();
        assert_eq!(
            denied.code.code(),
            ApplicationErrorCode::CapabilityDenied.code()
        );
    }
    assert_eq!(
        service.read().unwrap().document_source().unwrap(),
        ("# Policy\n\nOriginal.\n".into(), 0, "bpt-workspace".into())
    );

    // Explicit trusted registration retains replacement semantics.
    engine.register_agent("known", permissive_layers(AgentPermissionProfile::admin()));
    assert_eq!(
        engine.effective_profile("known"),
        AgentPermissionProfile::admin()
    );
    assert!(engine.effective_profile("known").request_external_execution);
    assert_eq!(
        engine
            .apply_mutation("known", &active, BufferRevision::INITIAL, vec![insertion()])
            .unwrap()
            .revision,
        1
    );
}

fn roles() -> [AgentPermissionProfile; 5] {
    [
        AgentPermissionProfile::observer(),
        AgentPermissionProfile::reviewer(),
        AgentPermissionProfile::proposer(),
        AgentPermissionProfile::editor(),
        AgentPermissionProfile::admin(),
    ]
}

fn builtin_scope_intersection(left: &ScopeRule, right: &ScopeRule) -> ScopeRule {
    match (left, right) {
        (ScopeRule::Deny, _) | (_, ScopeRule::Deny) => ScopeRule::Deny,
        (ScopeRule::ActiveDocument, ScopeRule::ActiveDocument) => ScopeRule::ActiveDocument,
        (ScopeRule::ActiveDocumentAndWorkspace, _)
        | (_, ScopeRule::ActiveDocumentAndWorkspace)
        | (ScopeRule::ActiveDocument, ScopeRule::ActiveWorkspace)
        | (ScopeRule::ActiveWorkspace, ScopeRule::ActiveDocument) => {
            ScopeRule::ActiveDocumentAndWorkspace
        }
        (ScopeRule::ActiveWorkspace, ScopeRule::ActiveWorkspace) => ScopeRule::ActiveWorkspace,
        _ => panic!("this oracle is only for built-in profiles"),
    }
}

fn literal_builtin_intersect(
    left: &AgentPermissionProfile,
    right: &AgentPermissionProfile,
) -> AgentPermissionProfile {
    let mutate_document = builtin_scope_intersection(&left.mutate_document, &right.mutate_document);
    AgentPermissionProfile {
        read_document: builtin_scope_intersection(&left.read_document, &right.read_document),
        mutate_document,
        propose_transaction: left.propose_transaction && right.propose_transaction,
        navigate_human_ui: left.navigate_human_ui && right.navigate_human_ui,
        read_git: left.read_git && right.read_git,
        request_external_execution: left.request_external_execution
            && right.request_external_execution,
        propose_only: left.propose_only
            || right.propose_only
            || (left.mutate_document == ScopeRule::Deny),
    }
}

// traceability: untraced - BPT-01..02 built-in role matrix monotonicity, idempotence, and left-operand ceiling order (EX-415).
// mutant: M4 swap intersect operands in PermissionEngine::tighten_policy to new_editor_policy.intersect(&intersection.user_editor_policy).
#[test]
fn bpt_04_builtin_role_matrix_and_operand_order() {
    let (mut engine, _service) = fixture();
    for original in roles() {
        for first in roles() {
            for next in roles() {
                engine.register_agent("matrix", permissive_layers(original.clone()));
                // permissive_layers still has an Admin transport with a workspace read ceiling.
                let expected_first = literal_builtin_intersect(
                    &literal_builtin_intersect(&original, &first),
                    &AgentPermissionProfile::admin(),
                );
                engine.tighten_policy("matrix", &first);
                assert_eq!(
                    engine.effective_profile("matrix"),
                    expected_first,
                    "first step failed: original={original:?}, first={first:?}"
                );
                let expected_next = literal_builtin_intersect(&expected_first, &next);
                engine.tighten_policy("matrix", &next);
                assert_eq!(
                    engine.effective_profile("matrix"),
                    expected_next,
                    "second step failed: original={original:?}, first={first:?}, next={next:?}"
                );
                let once = engine.intersections.clone();
                engine.tighten_policy("matrix", &next);
                assert_eq!(
                    engine.intersections, once,
                    "repeating one narrowing is not idempotent"
                );
            }
        }
    }

    // Pin current.intersect(&requested) operand order: when current user_editor_policy has
    // mutate_document == Deny and propose_only == false, current.intersect(&editor()) sets
    // stored user_editor_policy.propose_only = true via the left-operand Deny rule.
    let deny_mutate_non_propose = AgentPermissionProfile {
        read_document: ScopeRule::ActiveDocument,
        mutate_document: ScopeRule::Deny,
        propose_transaction: false,
        navigate_human_ui: false,
        read_git: false,
        request_external_execution: false,
        propose_only: false,
    };
    engine.register_agent("operand_order", permissive_layers(deny_mutate_non_propose));
    engine.tighten_policy("operand_order", &AgentPermissionProfile::editor());
    assert!(
        engine
            .intersections
            .get("operand_order")
            .unwrap()
            .user_editor_policy
            .propose_only,
        "stored user_editor_policy must evaluate old.intersect(&new) so left-operand Deny sets propose_only"
    );
}
