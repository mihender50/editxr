//! AWR-01..04 (#414, F-022): the A2A boundary routes a workspace name only to a service whose reported identity is exactly that name.
//!
//! Every scenario uses in-memory services behind a probe wrapper that counts identity reads and mutation calls, can report another
//! identity, and can fail its identity read. Nothing here opens a socket, a file or a process.

#![allow(
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::doc_markdown
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp};
use editxr_ipc::a2a::{A2aBoundaryManager, A2aTask, AgentTaskBinding};
use editxr_ipc::protocol::{ApplicationErrorCode, ErrorCode, JsonRpcErrorCode, ProtocolError};
use editxr_ipc::service::{
    BlockResult, EditorControlService, EditorInfoResult, FocusResult, GitStatusResult,
    InMemoryControlService, IntentDispatchResult, JumpResult, MutationResult, OutlineResult,
    ValidateResult,
};

/// An in-memory service with injectable identity behaviour and call counters.
struct Probe {
    inner: InMemoryControlService,
    /// When set, `editor_info` reports this identity instead of the real one.
    reported: Option<String>,
    /// When set, `editor_info` fails.
    info_fails: bool,
    info_reads: Arc<AtomicUsize>,
    apply_calls: Arc<AtomicUsize>,
}

struct Counters {
    info_reads: Arc<AtomicUsize>,
    apply_calls: Arc<AtomicUsize>,
}

impl Counters {
    fn reads(&self) -> usize {
        self.info_reads.load(Ordering::SeqCst)
    }
    fn applies(&self) -> usize {
        self.apply_calls.load(Ordering::SeqCst)
    }
}

fn probe(workspace: &str, text: &str) -> (Arc<RwLock<Probe>>, Counters) {
    let counters = Counters {
        info_reads: Arc::new(AtomicUsize::new(0)),
        apply_calls: Arc::new(AtomicUsize::new(0)),
    };
    let service = Probe {
        inner: InMemoryControlService::new(text, Some(workspace.into())),
        reported: None,
        info_fails: false,
        info_reads: Arc::clone(&counters.info_reads),
        apply_calls: Arc::clone(&counters.apply_calls),
    };
    (Arc::new(RwLock::new(service)), counters)
}

impl EditorControlService for Probe {
    fn editor_info(&self) -> Result<EditorInfoResult, ProtocolError> {
        self.info_reads.fetch_add(1, Ordering::SeqCst);
        if self.info_fails {
            return Err(ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InternalError),
                "probe: identity unobservable",
            ));
        }
        let mut info = self.inner.editor_info()?;
        if let Some(other) = &self.reported {
            info.workspace_id.clone_from(other);
        }
        Ok(info)
    }
    fn document_outline(&self) -> Result<OutlineResult, ProtocolError> {
        self.inner.document_outline()
    }
    fn document_get_block(&self, block_id: &str) -> Result<BlockResult, ProtocolError> {
        self.inner.document_get_block(block_id)
    }
    fn document_get_range(&self, start: usize, end: usize) -> Result<String, ProtocolError> {
        self.inner.document_get_range(start, end)
    }
    fn document_source(&self) -> Result<(String, u64, String), ProtocolError> {
        self.inner.document_source()
    }
    fn selection_state(&self) -> Result<String, ProtocolError> {
        self.inner.selection_state()
    }
    fn git_status(&self) -> Result<GitStatusResult, ProtocolError> {
        self.inner.git_status()
    }
    fn document_validate(&self) -> Result<ValidateResult, ProtocolError> {
        self.inner.document_validate()
    }
    fn editor_focus_block(&mut self, block_id: &str) -> Result<FocusResult, ProtocolError> {
        self.inner.editor_focus_block(block_id)
    }
    fn editor_jump_to_heading(&mut self, heading: &str) -> Result<JumpResult, ProtocolError> {
        self.inner.editor_jump_to_heading(heading)
    }
    fn document_apply_transaction(
        &mut self,
        workspace_id: &str,
        expected_rev: BufferRevision,
        ops: Vec<EditOp>,
        origin_client: ClientId,
    ) -> Result<MutationResult, ProtocolError> {
        self.apply_calls.fetch_add(1, Ordering::SeqCst);
        self.inner
            .document_apply_transaction(workspace_id, expected_rev, ops, origin_client)
    }
    fn dispatch_intent(
        &mut self,
        user_prompt: &str,
        selected_text: &str,
        model: Option<&str>,
    ) -> Result<IntentDispatchResult, ProtocolError> {
        self.inner
            .dispatch_intent(user_prompt, selected_text, model)
    }
}

fn insert(text: &str) -> Vec<EditOp> {
    vec![EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: text.into(),
    }]
}

fn source(service: &Arc<RwLock<Probe>>) -> (String, u64, String) {
    service.read().unwrap().inner.document_source().unwrap()
}

fn code(err: &ProtocolError) -> i64 {
    err.code.code()
}

const MISMATCH: i64 = 1002;

fn manager(
    primary: &Arc<RwLock<Probe>>,
    worktrees: &[(&str, &Arc<RwLock<Probe>>)],
) -> A2aBoundaryManager<Probe> {
    let mut manager = A2aBoundaryManager::new(Arc::clone(primary));
    manager.authorize_agent("herdr:supervisor", "tok-1");
    for (key, service) in worktrees {
        manager.register_worktree(*key, Arc::clone(service));
    }
    manager
}

fn skill(manager: &A2aBoundaryManager<Probe>) -> String {
    manager
        .agent_card
        .skills
        .first()
        .expect("a default skill")
        .id
        .clone()
}

type TaskState = (Vec<(String, A2aTask)>, Vec<(String, AgentTaskBinding)>);

fn task_state(manager: &A2aBoundaryManager<Probe>) -> TaskState {
    let mut tasks: Vec<_> = manager
        .tasks
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut bindings: Vec<_> = manager
        .bindings
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    tasks.sort_by(|a, b| a.0.cmp(&b.0));
    bindings.sort_by(|a, b| a.0.cmp(&b.0));
    (tasks, bindings)
}

// traceability: untraced - AWR-01 #414: a query, mutation or delegation naming an unknown workspace refuses and changes no service
#[test]
fn unknown_workspace_never_routes_to_primary() {
    let (primary, primary_counts) = probe("ws-a", "# A\n");
    let (other, other_counts) = probe("ws-b", "# B\n");
    let mut manager = manager(&primary, &[("ws-b", &other)]);
    let before = (source(&primary), source(&other));

    // AWR-01: query, mutation and delegation to an unknown workspace all refuse.
    let query = manager.query_editor_info("ws-c").unwrap_err();
    assert_eq!(
        code(&query),
        MISMATCH,
        "query must refuse an unknown workspace: {query:?}"
    );
    let mutate = manager
        .apply_agent_mutation(
            "ws-c",
            BufferRevision::INITIAL,
            insert("INTRUDER "),
            "herdr:supervisor",
            Some("tok-1"),
        )
        .unwrap_err();
    assert_eq!(
        code(&mutate),
        MISMATCH,
        "mutation must refuse an unknown workspace: {mutate:?}"
    );
    let skill = skill(&manager);
    let delegated = manager
        .delegate_task(
            "herdr:supervisor",
            Some("tok-1"),
            "t-unknown",
            &skill,
            "ws-c",
            Vec::new(),
        )
        .unwrap_err();
    assert_eq!(
        code(&delegated),
        MISMATCH,
        "delegation must refuse an unknown workspace: {delegated:?}"
    );

    assert_eq!(
        (source(&primary), source(&other)),
        before,
        "no document source or revision may change"
    );
    assert_eq!(
        primary_counts.applies() + other_counts.applies(),
        0,
        "no service may see a mutation"
    );
}

// traceability: untraced - AWR-01 #414: near-miss names never reach the primary when no worktree is registered
#[test]
fn unknown_workspace_never_routes_to_primary_even_with_no_registered_worktrees() {
    let (primary, counts) = probe("ws-a", "# A\n");
    let mut manager = manager(&primary, &[]);
    for name in ["", " ws-a", "ws-a ", "WS-A", "ws-a/", "other"] {
        assert_eq!(
            code(&manager.query_editor_info(name).unwrap_err()),
            MISMATCH,
            "{name:?}"
        );
        let err = manager
            .apply_agent_mutation(
                name,
                BufferRevision::INITIAL,
                insert("X"),
                "herdr:supervisor",
                Some("tok-1"),
            )
            .unwrap_err();
        assert_eq!(code(&err), MISMATCH, "{name:?}");
    }
    assert_eq!(source(&primary).1, 0);
    assert_eq!(counts.applies(), 0);
}

// traceability: untraced - AWR-01 #414: a refused delegation creates or replaces no task or binding
#[test]
fn unknown_workspace_never_creates_task_binding() {
    let (primary, _) = probe("ws-a", "# A\n");
    let mut manager = manager(&primary, &[]);
    let skill = skill(&manager);
    manager
        .delegate_task(
            "herdr:supervisor",
            Some("tok-1"),
            "t-old",
            &skill,
            "ws-a",
            Vec::new(),
        )
        .expect("a delegation to the exact primary identity is accepted");
    let before = task_state(&manager);
    assert_eq!(before.0.len(), 1);

    // A new id and an id that already exists: neither may create nor replace anything.
    for task_id in ["t-new", "t-old"] {
        let err = manager
            .delegate_task(
                "herdr:supervisor",
                Some("tok-1"),
                task_id,
                &skill,
                "ws-nowhere",
                Vec::new(),
            )
            .unwrap_err();
        assert_eq!(code(&err), MISMATCH, "{task_id}: {err:?}");
        assert_eq!(
            task_state(&manager),
            before,
            "{task_id}: tasks and bindings must be untouched"
        );
    }
    assert!(!manager.tasks.contains_key("t-new") && !manager.bindings.contains_key("t-new"));
}

// traceability: untraced - AWR-03 #414: an unreadable or different reported identity refuses and is never replaced by caller text
#[test]
fn failed_or_mismatched_identity_never_routes() {
    // A registered key whose service reports ANOTHER identity.
    let (primary, primary_counts) = probe("ws-a", "# A\n");
    let (liar, liar_counts) = probe("ws-b", "# B\n");
    liar.write().unwrap().reported = Some("ws-elsewhere".into());
    let mut manager = manager(&primary, &[("ws-b", &liar)]);
    let skill = skill(&manager);
    let before = (source(&primary), source(&liar));

    assert_eq!(
        code(&manager.query_editor_info("ws-b").unwrap_err()),
        MISMATCH
    );
    let err = manager
        .apply_agent_mutation(
            "ws-b",
            BufferRevision::INITIAL,
            insert("X"),
            "herdr:supervisor",
            Some("tok-1"),
        )
        .unwrap_err();
    assert_eq!(code(&err), MISMATCH);
    let err = manager
        .delegate_task(
            "herdr:supervisor",
            Some("tok-1"),
            "t-liar",
            &skill,
            "ws-b",
            Vec::new(),
        )
        .unwrap_err();
    assert_eq!(code(&err), MISMATCH);
    assert!(manager.tasks.is_empty() && manager.bindings.is_empty());
    assert_eq!(source(&primary), before.0);
    assert_eq!(source(&liar), before.1);
    assert_eq!(
        primary_counts.applies() + liar_counts.applies(),
        0,
        "a mismatched registration must not be routed to"
    );

    // A registered key whose identity cannot be read: the read error comes back, the caller's text is never substituted.
    liar.write().unwrap().reported = None;
    liar.write().unwrap().info_fails = true;
    let err = manager.query_editor_info("ws-b").unwrap_err();
    assert!(err.message.contains("unobservable"), "{err:?}");
    let err = manager
        .apply_agent_mutation(
            "ws-b",
            BufferRevision::INITIAL,
            insert("X"),
            "herdr:supervisor",
            Some("tok-1"),
        )
        .unwrap_err();
    assert!(err.message.contains("unobservable"), "{err:?}");
    assert_eq!(source(&liar), before.1);
    assert_eq!(liar_counts.applies(), 0);

    // The primary's identity cannot be read: neither its own name nor any other name routes to it.
    primary.write().unwrap().info_fails = true;
    for name in ["ws-a", "ws-c"] {
        assert!(manager.query_editor_info(name).is_err(), "{name}");
        assert!(manager
            .apply_agent_mutation(
                name,
                BufferRevision::INITIAL,
                insert("X"),
                "herdr:supervisor",
                Some("tok-1")
            )
            .is_err());
    }
    let err = manager
        .delegate_task(
            "herdr:supervisor",
            Some("tok-1"),
            "t-blind",
            &skill,
            "ws-a",
            Vec::new(),
        )
        .unwrap_err();
    assert!(err.message.contains("unobservable"), "{err:?}");
    assert!(manager.tasks.is_empty());
    primary.write().unwrap().info_fails = false;
    assert_eq!(source(&primary), before.0);
    assert_eq!(primary_counts.applies(), 0);
}

// traceability: untraced - AWR-02 #414: an exact registered key or exact primary identity routes only to its own service
#[test]
fn registered_worktree_is_isolated() {
    let (a, a_counts) = probe("ws-a", "# Same relative path\n");
    let (b, b_counts) = probe("ws-b", "# Same relative path\n");
    let mut manager = manager(&a, &[("ws-b", &b)]);
    let a_before = source(&a);

    // AWR-02: the exact registered key routes only to its own service, at its current revision.
    let result = manager
        .apply_agent_mutation(
            "ws-b",
            BufferRevision::INITIAL,
            insert("B only: "),
            "herdr:supervisor",
            Some("tok-1"),
        )
        .expect("exact worktree identity routes");
    assert_eq!(result.revision, 1);
    assert_eq!(source(&b).1, 1);
    assert!(source(&b).0.starts_with("B only: "));
    assert_eq!(
        source(&a),
        a_before,
        "the primary stays byte and revision identical"
    );
    assert_eq!((a_counts.applies(), b_counts.applies()), (0, 1));

    // A stale revision still refuses and changes nothing.
    let stale = manager
        .apply_agent_mutation(
            "ws-b",
            BufferRevision::INITIAL,
            insert("late "),
            "herdr:supervisor",
            Some("tok-1"),
        )
        .unwrap_err();
    assert_eq!(
        stale.code.code(),
        ApplicationErrorCode::RevisionConflict.code()
    );
    assert_eq!(source(&b).1, 1);

    // The exact primary identity routes only to the primary.
    manager
        .apply_agent_mutation(
            "ws-a",
            BufferRevision::INITIAL,
            insert("A only: "),
            "herdr:supervisor",
            Some("tok-1"),
        )
        .expect("exact primary identity routes");
    assert_eq!(source(&a).1, 1);
    assert!(source(&a).0.starts_with("A only: "));
    assert_eq!(source(&b).1, 1);
    assert!(!source(&b).0.contains("A only"));

    // Queries return each service's own information.
    assert_eq!(
        manager.query_editor_info("ws-a").unwrap().workspace_id,
        "ws-a"
    );
    assert_eq!(
        manager.query_editor_info("ws-b").unwrap().workspace_id,
        "ws-b"
    );

    // Delegation records the exact name only after resolving it.
    let skill = skill(&manager);
    for ws in ["ws-a", "ws-b"] {
        manager
            .delegate_task(
                "herdr:supervisor",
                Some("tok-1"),
                &format!("t-{ws}"),
                &skill,
                ws,
                Vec::new(),
            )
            .unwrap();
        assert_eq!(manager.tasks[&format!("t-{ws}")].workspace, ws);
        assert_eq!(manager.bindings[&format!("t-{ws}")].workspace, ws);
    }
}

// traceability: untraced - AWR-02 #414: an exact registered key keeps routing to its own service (existing behaviour)
#[test]
fn a_registered_key_wins_over_a_primary_with_the_same_identity() {
    // Existing behaviour kept: an exact registered key is routed to its own service.
    let (primary, primary_counts) = probe("ws-same", "# P\n");
    let (secondary, secondary_counts) = probe("ws-same", "# S\n");
    let mut manager = manager(&primary, &[("ws-same", &secondary)]);
    manager
        .apply_agent_mutation(
            "ws-same",
            BufferRevision::INITIAL,
            insert("X"),
            "herdr:supervisor",
            Some("tok-1"),
        )
        .unwrap();
    assert_eq!(
        (primary_counts.applies(), secondary_counts.applies()),
        (0, 1)
    );
}

// traceability: untraced - AWR-04 #414: authentication failure returns before any service is read or mutated
#[test]
fn invalid_auth_reads_no_service() {
    let (primary, primary_counts) = probe("ws-a", "# A\n");
    let (other, other_counts) = probe("ws-b", "# B\n");
    let mut manager = manager(&primary, &[("ws-b", &other)]);
    let skill = skill(&manager);
    let before = (source(&primary), source(&other));

    // AWR-04: every authentication failure returns before any service is observed, whatever the workspace.
    for (sender, token) in [
        ("rogue", Some("tok-1")),
        ("herdr:supervisor", Some("bad")),
        ("herdr:supervisor", None),
    ] {
        for ws in ["ws-a", "ws-b", "ws-nowhere"] {
            let err = manager
                .delegate_task(sender, token, "t-auth", &skill, ws, Vec::new())
                .unwrap_err();
            assert_eq!(
                err.code.code(),
                ApplicationErrorCode::CapabilityDenied.code(),
                "{sender} {token:?} {ws}"
            );
        }
    }
    for (agent, token) in [
        ("rogue", Some("tok-1")),
        ("herdr:supervisor", Some("bad")),
        ("herdr:supervisor", None),
    ] {
        for ws in ["ws-a", "ws-b", "ws-nowhere"] {
            let err = manager
                .apply_agent_mutation(ws, BufferRevision::INITIAL, insert("X"), agent, token)
                .unwrap_err();
            assert_eq!(
                err.code.code(),
                ApplicationErrorCode::CapabilityDenied.code(),
                "{agent} {token:?} {ws}"
            );
        }
    }
    assert_eq!(
        primary_counts.reads() + other_counts.reads(),
        0,
        "an unauthenticated request must not read any service"
    );
    assert_eq!(primary_counts.applies() + other_counts.applies(), 0);
    assert!(manager.tasks.is_empty() && manager.bindings.is_empty());
    assert_eq!((source(&primary), source(&other)), before);
}

// traceability: untraced - AWR-03 #414: a poisoned lock refuses and is not replaced by caller text
#[test]
fn a_poisoned_lock_refuses_and_is_never_replaced_by_caller_text() {
    let (primary, _) = probe("ws-a", "# A\n");
    let (other, other_counts) = probe("ws-b", "# B\n");
    let mut manager = manager(&primary, &[("ws-b", &other)]);
    let skill = skill(&manager);
    let poisoned = Arc::clone(&primary);
    let _ = std::thread::spawn(move || {
        let _guard = poisoned.write().unwrap();
        panic!("poison the primary lock");
    })
    .join();
    assert!(primary.is_poisoned());

    for name in ["ws-a", "ws-unknown"] {
        let err = manager.query_editor_info(name).unwrap_err();
        assert_eq!(
            err.code.code(),
            JsonRpcErrorCode::InternalError.code(),
            "{name}: {err:?}"
        );
        let err = manager
            .apply_agent_mutation(
                name,
                BufferRevision::INITIAL,
                insert("X"),
                "herdr:supervisor",
                Some("tok-1"),
            )
            .unwrap_err();
        assert_eq!(
            err.code.code(),
            JsonRpcErrorCode::InternalError.code(),
            "{name}: {err:?}"
        );
        let err = manager
            .delegate_task(
                "herdr:supervisor",
                Some("tok-1"),
                "t-poison",
                &skill,
                name,
                Vec::new(),
            )
            .unwrap_err();
        assert_eq!(
            err.code.code(),
            JsonRpcErrorCode::InternalError.code(),
            "{name}: {err:?}"
        );
    }
    assert!(manager.tasks.is_empty() && manager.bindings.is_empty());
    // The healthy worktree is untouched by the failed attempts and still routes.
    assert_eq!((source(&other).1, other_counts.applies()), (0, 0));
    manager
        .apply_agent_mutation(
            "ws-b",
            BufferRevision::INITIAL,
            insert("B: "),
            "herdr:supervisor",
            Some("tok-1"),
        )
        .unwrap();
    assert_eq!(source(&other).1, 1);
}
