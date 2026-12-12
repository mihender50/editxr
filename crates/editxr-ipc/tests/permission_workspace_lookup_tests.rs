//! MWF-01..03: authoritative workspace lookup must precede an authorized mutation.
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp, History};
use editxr_ipc::json::JsonValue;
use editxr_ipc::permission::{AgentPermissionProfile, CapabilityIntersection, PermissionEngine};
use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode, ProtocolError};
use editxr_ipc::service::{
    BlockResult, EditorControlService, EditorInfoResult, FocusResult, GitStatusResult,
    InMemoryControlService, IntentDispatchResult, JumpResult, MutationResult, OutlineResult,
    ValidateResult,
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Lookup,
    Mutation(String, BufferRevision, Vec<EditOp>, ClientId),
    Other(&'static str),
}

struct RecordingService {
    inner: InMemoryControlService,
    lookup_error: Option<ProtocolError>,
    events: Arc<Mutex<Vec<Event>>>,
}

macro_rules! forward {
    ($s:ident, $method:ident $(, $arg:expr)*) => {{
        $s.events.lock().unwrap().push(Event::Other(stringify!($method)));
        $s.inner.$method($($arg),*)
    }};
}

impl EditorControlService for RecordingService {
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        self.events.lock().unwrap().push(Event::Lookup);
        match &self.lookup_error {
            Some(error) => Err(error.clone()),
            None => self.inner.editor_info(),
        }
    }
    fn document_outline(&self) -> Result<OutlineResult, ProtocolError> {
        forward!(self, document_outline)
    }
    fn document_get_block(&self, id: &str) -> Result<BlockResult, ProtocolError> {
        forward!(self, document_get_block, id)
    }
    fn document_get_range(&self, start: usize, end: usize) -> Result<String, ProtocolError> {
        forward!(self, document_get_range, start, end)
    }
    fn document_source(&self) -> Result<(String, u64, String), ProtocolError> {
        forward!(self, document_source)
    }
    fn selection_state(&self) -> Result<String, ProtocolError> {
        forward!(self, selection_state)
    }
    fn git_status(&self) -> Result<GitStatusResult, ProtocolError> {
        forward!(self, git_status)
    }
    fn document_validate(&self) -> Result<ValidateResult, ProtocolError> {
        forward!(self, document_validate)
    }
    fn editor_focus_block(&mut self, id: &str) -> Result<FocusResult, ProtocolError> {
        forward!(self, editor_focus_block, id)
    }
    fn editor_jump_to_heading(&mut self, heading: &str) -> Result<JumpResult, ProtocolError> {
        forward!(self, editor_jump_to_heading, heading)
    }
    fn document_apply_transaction(
        &mut self,
        workspace: &str,
        revision: BufferRevision,
        ops: Vec<EditOp>,
        client: ClientId,
    ) -> Result<MutationResult, ProtocolError> {
        self.events.lock().unwrap().push(Event::Mutation(
            workspace.into(),
            revision,
            ops.clone(),
            client.clone(),
        ));
        self.inner
            .document_apply_transaction(workspace, revision, ops, client)
    }
    fn dispatch_intent(
        &mut self,
        prompt: &str,
        selected: &str,
        model: Option<&str>,
    ) -> Result<IntentDispatchResult, ProtocolError> {
        forward!(self, dispatch_intent, prompt, selected, model)
    }
}

struct Fixture {
    engine: PermissionEngine<RecordingService>,
    service: Arc<RwLock<RecordingService>>,
    events: Arc<Mutex<Vec<Event>>>,
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    source_revision_workspace: (String, u64, String),
    history: History,
    selection: String,
}

impl Fixture {
    fn new(workspace: &str, lookup_error: Option<ProtocolError>) -> Self {
        let events = Arc::new(Mutex::new(Vec::new()));
        let service = Arc::new(RwLock::new(RecordingService {
            inner: InMemoryControlService::new("base\n", Some(workspace.into())),
            lookup_error,
            events: Arc::clone(&events),
        }));
        let mut engine = PermissionEngine::new("/virtual/doc.md", "/virtual", Arc::clone(&service));
        engine.register_agent("writer", intersection(AgentPermissionProfile::editor()));
        Self {
            engine,
            service,
            events,
        }
    }

    fn snapshot(&self) -> Snapshot {
        let service = self
            .service
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Snapshot {
            source_revision_workspace: service.inner.document_source().unwrap(),
            history: service.inner.state.document.history().clone(),
            selection: service.inner.selection_state().unwrap(),
        }
    }
}

fn intersection(profile: AgentPermissionProfile) -> CapabilityIntersection {
    CapabilityIntersection::new(
        profile,
        AgentPermissionProfile::admin(),
        AgentPermissionProfile::admin(),
    )
}

fn operations() -> Vec<EditOp> {
    [("start", "prefix "), ("end", " suffix")]
        .into_iter()
        .map(|(anchor, text)| EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId(anchor.into()),
                affinity: Affinity::After,
            },
            text: text.into(),
        })
        .collect()
}

// traceability: untraced - MWF-01 exact lookup error and canonical-state refusal; no protected catalog edit (EX-r1095-415).
// mutants: M1 restore default fallback; M2 replace the authoritative error with a generic error.
#[test]
fn mwf_01_workspace_lookup_error_never_reaches_mutation() {
    let error = ProtocolError::new(
        ErrorCode::Application(ApplicationErrorCode::WorkspaceMismatch),
        "fixture authoritative workspace lookup unavailable",
    )
    .with_data(JsonValue::Object(vec![(
        "lookup".into(),
        JsonValue::String("distinct detail".into()),
    )]));
    // A real default workspace makes the old fallback actually mutate successfully.
    let mut f = Fixture::new("default", Some(error.clone()));
    let before = f.snapshot();
    let result = f.engine.apply_mutation(
        "writer",
        Path::new("/virtual/doc.md"),
        BufferRevision::INITIAL,
        operations(),
    );
    assert_eq!(
        *f.events.lock().unwrap(),
        vec![Event::Lookup],
        "lookup failure must never reach mutation"
    );
    assert_eq!(
        result,
        Err(error),
        "preserve the full authoritative ProtocolError"
    );
    assert_eq!(
        f.snapshot(),
        before,
        "lookup failure preserves bytes, revision, workspace, full History and selection"
    );
}

// traceability: untraced - MWF-02/03 exact forwarding, legitimate default, authorization-first and existing refusals (EX-r1095-415).
// mutants: M3 hardcode default; M4 lookup before authorization.
#[test]
fn mwf_02_success_preserves_workspace_identity_and_authorization_order() {
    for workspace in ["default", "workspace-λ-42"] {
        let mut f = Fixture::new(workspace, None);
        let ops = operations();
        let result = f.engine.apply_mutation(
            "writer",
            Path::new("/virtual/doc.md"),
            BufferRevision::INITIAL,
            ops.clone(),
        );
        assert!(
            result.is_ok(),
            "successful lookup must forward the exact workspace: {result:?}"
        );
        let result = result.unwrap();
        assert_eq!(
            *f.events.lock().unwrap(),
            vec![
                Event::Lookup,
                Event::Mutation(
                    workspace.into(),
                    BufferRevision::INITIAL,
                    ops,
                    ClientId("agent:writer".into())
                )
            ]
        );
        assert_eq!(result.workspace_id, workspace);
        assert_eq!(result.previous_revision, 0);
        assert_eq!(result.revision, 1);
        assert_eq!(
            f.snapshot().source_revision_workspace,
            ("prefix base\n suffix".into(), 1, workspace.into())
        );
    }
    let mut f = Fixture::new("default", None);
    f.engine
        .register_agent("reviewer", intersection(AgentPermissionProfile::reviewer()));
    for agent in ["reviewer", "unknown"] {
        let before = f.snapshot();
        let error = f
            .engine
            .apply_mutation(
                agent,
                Path::new("/virtual/doc.md"),
                BufferRevision::INITIAL,
                operations(),
            )
            .unwrap_err();
        assert_eq!(
            error.code,
            ErrorCode::Application(ApplicationErrorCode::CapabilityDenied)
        );
        assert!(
            f.events.lock().unwrap().is_empty(),
            "authorization denial must precede all service access"
        );
        assert_eq!(f.snapshot(), before);
    }
    assert_stale_and_poison_controls();
}

fn assert_stale_and_poison_controls() {
    let mut f = Fixture::new("default", None);
    let before = f.snapshot();
    let result = f.engine.apply_mutation(
        "writer",
        Path::new("/virtual/doc.md"),
        BufferRevision::from_u64(99),
        operations(),
    );
    assert_eq!(result, Err(ProtocolError::revision_conflict(99, 0)));
    assert_eq!(f.snapshot(), before);
    assert_eq!(
        *f.events.lock().unwrap(),
        vec![
            Event::Lookup,
            Event::Mutation(
                "default".into(),
                BufferRevision::from_u64(99),
                operations(),
                ClientId("agent:writer".into())
            )
        ]
    );
    let mut f = Fixture::new("default", None);
    let before = f.snapshot();
    let service = Arc::clone(&f.service);
    assert!(std::thread::spawn(move || {
        let _guard = service.write().unwrap();
        panic!("intentional fixture lock poison");
    })
    .join()
    .is_err());
    let denied = f
        .engine
        .apply_mutation(
            "unknown",
            Path::new("/virtual/doc.md"),
            BufferRevision::INITIAL,
            operations(),
        )
        .unwrap_err();
    assert_eq!(
        denied.code,
        ErrorCode::Application(ApplicationErrorCode::CapabilityDenied),
        "authorization denial must precede even a poisoned service lock"
    );
    assert!(f.events.lock().unwrap().is_empty());
    let result = f.engine.apply_mutation(
        "writer",
        Path::new("/virtual/doc.md"),
        BufferRevision::INITIAL,
        operations(),
    );
    assert_eq!(
        result,
        Err(ProtocolError::new(
            ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
            "Control service lock poisoned"
        ))
    );
    assert!(f.events.lock().unwrap().is_empty());
    assert_eq!(f.snapshot(), before);
}
