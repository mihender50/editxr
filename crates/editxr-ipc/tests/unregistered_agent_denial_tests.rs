//! F-023 / UAD-01..04: unknown identities have no implicit document permission.
//! Private in-memory service and virtual paths only; no external transport or live server.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp};
use editxr_ipc::permission::{
    AgentOperation, AgentPermissionProfile, CapabilityIntersection, PermissionEngine, ScopeRule,
};
use editxr_ipc::protocol::{ApplicationErrorCode, ProtocolError};
use editxr_ipc::service::{
    BlockResult, EditorControlService, EditorInfoResult, FocusResult, GitStatusResult,
    InMemoryControlService, IntentDispatchResult, JumpResult, MutationResult, OutlineResult,
    ValidateResult,
};

struct RecordingService {
    inner: InMemoryControlService,
    calls: Arc<AtomicUsize>,
}

macro_rules! record {
    ($service:ident, $method:ident $(, $arg:expr)*) => {{
        $service.calls.fetch_add(1, Ordering::SeqCst);
        $service.inner.$method($($arg),*)
    }};
}

impl EditorControlService for RecordingService {
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        record!(self, editor_info)
    }
    fn document_outline(&self) -> Result<OutlineResult, ProtocolError> {
        record!(self, document_outline)
    }
    fn document_get_block(&self, block_id: &str) -> Result<BlockResult, ProtocolError> {
        record!(self, document_get_block, block_id)
    }
    fn document_get_range(&self, start: usize, end: usize) -> Result<String, ProtocolError> {
        record!(self, document_get_range, start, end)
    }
    fn document_source(&self) -> Result<(String, u64, String), ProtocolError> {
        record!(self, document_source)
    }
    fn selection_state(&self) -> Result<String, ProtocolError> {
        record!(self, selection_state)
    }
    fn git_status(&self) -> Result<GitStatusResult, ProtocolError> {
        record!(self, git_status)
    }
    fn document_validate(&self) -> Result<ValidateResult, ProtocolError> {
        record!(self, document_validate)
    }
    fn editor_focus_block(&mut self, block_id: &str) -> Result<FocusResult, ProtocolError> {
        record!(self, editor_focus_block, block_id)
    }
    fn editor_jump_to_heading(&mut self, heading: &str) -> Result<JumpResult, ProtocolError> {
        record!(self, editor_jump_to_heading, heading)
    }
    fn document_apply_transaction(
        &mut self,
        workspace_id: &str,
        expected_rev: BufferRevision,
        ops: Vec<EditOp>,
        origin_client: ClientId,
    ) -> Result<MutationResult, ProtocolError> {
        record!(
            self,
            document_apply_transaction,
            workspace_id,
            expected_rev,
            ops,
            origin_client
        )
    }
    fn dispatch_intent(
        &mut self,
        user_prompt: &str,
        selected_text: &str,
        model: Option<&str>,
    ) -> Result<IntentDispatchResult, ProtocolError> {
        record!(self, dispatch_intent, user_prompt, selected_text, model)
    }
}

type PermissionFixture = (
    PermissionEngine<RecordingService>,
    Arc<RwLock<RecordingService>>,
    Arc<AtomicUsize>,
);

fn fixture() -> PermissionFixture {
    let calls = Arc::new(AtomicUsize::new(0));
    let service = Arc::new(RwLock::new(RecordingService {
        inner: InMemoryControlService::new("# Private\n\nOriginal.\n", Some("private".into())),
        calls: Arc::clone(&calls),
    }));
    let engine = PermissionEngine::new(
        "/virtual/work/doc.md",
        "/virtual/work",
        Arc::clone(&service),
    );
    (engine, service, calls)
}

fn intersection(profile: AgentPermissionProfile) -> CapabilityIntersection {
    CapabilityIntersection::new(
        profile,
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
        text: "changed ".into(),
    }
}

// traceability: untraced - Protected F-023 catalog mapping deferred by this slice; UAD-01: unknown profile is denial without implicit enrollment.
#[test]
fn uad_01_unknown_profile_is_deny_without_registration() {
    let (mut engine, _, calls) = fixture();
    engine.register_agent("existing", intersection(AgentPermissionProfile::editor()));
    let before = engine.intersections.clone();
    let expected = AgentPermissionProfile {
        read_document: ScopeRule::Deny,
        mutate_document: ScopeRule::Deny,
        propose_transaction: false,
        navigate_human_ui: false,
        read_git: false,
        request_external_execution: false,
        propose_only: true,
    };
    for id in ["ghost", "", "GHOST"] {
        assert_eq!(engine.effective_profile(id), expected, "identity {id:?}");
        assert_eq!(engine.intersections, before);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

// traceability: untraced - Protected F-023 catalog mapping deferred by this slice; UAD-02: every operation denies an unregistered identity, even on the active document.
#[test]
fn uad_02_unknown_operations_fail_closed() {
    let (engine, _, calls) = fixture();
    let operations = [
        AgentOperation::ReadDocument,
        AgentOperation::MutateDocument,
        AgentOperation::ProposeTransaction,
        AgentOperation::NavigateUi,
        AgentOperation::ReadGit,
    ];
    for id in ["ghost", ""] {
        for target in [
            &engine.active_document,
            &PathBuf::from("/virtual/work/other.md"),
            &PathBuf::from("/elsewhere/doc.md"),
        ] {
            let observed: Vec<_> = operations
                .iter()
                .map(|op| {
                    engine
                        .authorize(id, *op, target)
                        .map_err(|err| err.code.code())
                })
                .collect();
            assert_eq!(
                observed,
                vec![Err(ApplicationErrorCode::CapabilityDenied.code()); operations.len()],
                "{id:?} on {target:?}"
            );
        }
    }
    assert!(engine.intersections.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

// traceability: untraced - Protected F-023 catalog mapping deferred by this slice; UAD-03: rejected wrappers never enter the service or change source, revision or registrations.
#[test]
fn uad_03_unknown_wrappers_never_call_service() {
    let (mut engine, service, calls) = fixture();
    engine.register_agent("existing", intersection(AgentPermissionProfile::editor()));
    let before = service.read().unwrap().inner.document_source().unwrap();
    let registrations = engine.intersections.clone();
    let active = engine.active_document.clone();
    // Exercise all wrappers before assertions so the base exposes both implicit read and proposal grants.
    let read = engine
        .query_editor_info("ghost")
        .map(|_| ())
        .map_err(|e| e.code.code());
    let write = engine
        .apply_mutation("ghost", &active, BufferRevision::INITIAL, vec![insertion()])
        .map(|_| ())
        .map_err(|e| e.code.code());
    let proposal = engine
        .submit_proposal("ghost", &active, &[insertion()])
        .map(|_| ())
        .map_err(|e| e.code.code());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "refusal must precede every service call"
    );
    assert_eq!(
        service.read().unwrap().inner.document_source().unwrap(),
        before
    );
    assert_eq!(engine.intersections, registrations);
    let denied = Err(ApplicationErrorCode::CapabilityDenied.code());
    assert_eq!([read, write, proposal], [denied; 3]);
}

// traceability: untraced - Protected F-023 catalog mapping deferred by this slice; UAD-04: explicit registration and policy intersection preserve Observer/Editor controls.
#[test]
fn uad_04_registration_and_tightening_preserve_roles() {
    let (mut engine, service, calls) = fixture();
    let active = engine.active_document.clone();
    // A prior attempt must not stick a denial profile into the registration map.
    let _ = engine.query_editor_info("ghost");
    assert!(!engine.intersections.contains_key("ghost"));
    engine.register_agent("ghost", intersection(AgentPermissionProfile::observer()));
    assert_eq!(
        engine.effective_profile("ghost"),
        AgentPermissionProfile {
            read_document: ScopeRule::ActiveDocumentAndWorkspace,
            ..AgentPermissionProfile::observer()
        }
    );
    assert_eq!(engine.query_editor_info("ghost").unwrap().revision, 0);
    let calls_before_proposal = calls.load(Ordering::SeqCst);
    let denied_proposal = engine
        .submit_proposal("ghost", &active, &[insertion()])
        .unwrap_err();
    assert_eq!(
        denied_proposal.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert_eq!(calls.load(Ordering::SeqCst), calls_before_proposal);
    let before = service.read().unwrap().inner.document_source().unwrap();
    let read_calls = calls.load(Ordering::SeqCst);
    let denied = engine
        .apply_mutation("ghost", &active, BufferRevision::INITIAL, vec![insertion()])
        .unwrap_err();
    assert_eq!(
        denied.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert_eq!(calls.load(Ordering::SeqCst), read_calls);
    assert_eq!(
        service.read().unwrap().inner.document_source().unwrap(),
        before
    );
    engine.register_agent("writer", intersection(AgentPermissionProfile::editor()));
    assert_eq!(
        engine.effective_profile("writer"),
        AgentPermissionProfile::editor()
    );
    let changed = engine
        .apply_mutation(
            "writer",
            &active,
            BufferRevision::INITIAL,
            vec![insertion()],
        )
        .unwrap();
    assert_eq!(changed.revision, 1);
    assert_ne!(
        service.read().unwrap().inner.document_source().unwrap().0,
        before.0
    );
    engine.tighten_policy("writer", &AgentPermissionProfile::observer());
    let tightened = engine.intersections.clone();
    let before = service.read().unwrap().inner.document_source().unwrap();
    assert_eq!(engine.query_editor_info("writer").unwrap().revision, 1);
    let read_calls = calls.load(Ordering::SeqCst);
    let denied = engine
        .apply_mutation(
            "writer",
            &active,
            BufferRevision::from_u64(1),
            vec![insertion()],
        )
        .unwrap_err();
    assert_eq!(
        denied.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    assert_eq!(calls.load(Ordering::SeqCst), read_calls);
    assert_eq!(
        service.read().unwrap().inner.document_source().unwrap(),
        before
    );
    assert_eq!(engine.intersections, tightened);
}
