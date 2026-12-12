//! A2A-AUTH1 (ruling 1030, F-022-UNW-01): `apply_agent_mutation` verifies the
//! agent's authentication before it touches any workspace.

use std::sync::{Arc, RwLock};

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, EditOp};
use editxr_ipc::a2a::A2aBoundaryManager;
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};

fn denied_code() -> i64 {
    ApplicationErrorCode::CapabilityDenied.code()
}

fn service(workspace: &str, text: &str) -> Arc<RwLock<InMemoryControlService>> {
    Arc::new(RwLock::new(InMemoryControlService::new(
        text,
        Some(workspace.into()),
    )))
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

fn snapshot(service: &Arc<RwLock<InMemoryControlService>>) -> (String, u64, String) {
    service.read().unwrap().document_source().unwrap()
}

// traceability: untraced - A2A-AUTH1-02 ruling 1030: an agent that was never authorized cannot mutate
#[test]
fn a2a_auth1_unauthorized_agent_cannot_mutate() {
    let svc = service("ws-main", "# Doc\n");
    let before = snapshot(&svc);
    let mut manager = A2aBoundaryManager::new(Arc::clone(&svc));
    let err = manager
        .apply_agent_mutation(
            "ws-main",
            BufferRevision::INITIAL,
            insert("pwned "),
            "intruder",
            Some("anything"),
        )
        .unwrap_err();
    assert_eq!(err.code.code(), denied_code());
    assert_eq!(snapshot(&svc), before);
}

// traceability: untraced - A2A-AUTH1-02 ruling 1030: a wrong or missing token is refused, bytes unchanged
#[test]
fn a2a_auth1_wrong_or_missing_token_is_refused() {
    let svc = service("ws-main", "# Doc\n");
    let before = snapshot(&svc);
    let mut manager = A2aBoundaryManager::new(Arc::clone(&svc));
    manager.authorize_agent("agent-a", "t-1");
    for token in [Some("t-2"), Some(""), None] {
        let err = manager
            .apply_agent_mutation(
                "ws-main",
                BufferRevision::INITIAL,
                insert("x"),
                "agent-a",
                token,
            )
            .unwrap_err();
        assert_eq!(err.code.code(), denied_code(), "token {token:?}");
        assert_eq!(snapshot(&svc), before, "token {token:?}");
    }
}

// traceability: untraced - A2A-AUTH1-02 ruling 1030: the refusal also protects a registered worktree
#[test]
fn a2a_auth1_unauthorized_mutation_of_a_registered_worktree_changes_nothing() {
    let main = service("ws-main", "# Main\n");
    let wt = service("wt", "# Worktree\n");
    let (main_before, wt_before) = (snapshot(&main), snapshot(&wt));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&main));
    manager.register_worktree("wt", Arc::clone(&wt));
    manager.authorize_agent("agent-a", "t-1");
    let err = manager
        .apply_agent_mutation(
            "wt",
            BufferRevision::INITIAL,
            insert("x"),
            "intruder",
            Some("t-1"),
        )
        .unwrap_err();
    assert_eq!(err.code.code(), denied_code());
    assert_eq!((snapshot(&main), snapshot(&wt)), (main_before, wt_before));
}

// traceability: untraced - A2A-AUTH1-03 ruling 1030: an authorized agent with a valid token still edits
#[test]
fn a2a_auth1_authorized_agent_with_a_valid_token_still_edits() {
    let svc = service("ws-main", "# Doc\n");
    let mut manager = A2aBoundaryManager::new(Arc::clone(&svc));
    manager.authorize_agent("agent-a", "t-1");
    let result = manager
        .apply_agent_mutation(
            "ws-main",
            BufferRevision::INITIAL,
            insert("ok "),
            "agent-a",
            Some("t-1"),
        )
        .expect("authorized mutation applies");
    assert_eq!(result.revision, 1);
    assert_eq!(snapshot(&svc).1, 1);
}

// traceability: untraced - A2A-AUTH1-05 ruling 1030: the refusal text never echoes the presented token
#[test]
fn a2a_auth1_refusal_does_not_echo_the_token() {
    let svc = service("ws-main", "# Doc\n");
    let mut manager = A2aBoundaryManager::new(Arc::clone(&svc));
    manager.authorize_agent("agent-a", "t-1");
    let err = manager
        .apply_agent_mutation(
            "ws-main",
            BufferRevision::INITIAL,
            insert("x"),
            "agent-a",
            Some("guessed-secret-9"),
        )
        .unwrap_err();
    assert!(!err.message.contains("guessed-secret-9"), "{}", err.message);
}

// traceability: untraced - A2A-AUTH1-04 ruling 1030: a writing method that skips verify_auth fails this scan
#[test]
fn a2a_auth1_every_writing_method_verifies_auth_first() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/a2a.rs");
    let text = std::fs::read_to_string(path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.starts_with("    pub fn ") || l.starts_with("    fn "))
        .map(|(i, _)| i)
        .collect();
    let mut checked = 0;
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(lines.len());
        let body = lines[start..end].join("\n");
        let writes = [
            "document_apply_transaction(",
            "self.tasks.insert(",
            "self.bindings.insert(",
        ];
        let first_write = writes.iter().filter_map(|w| body.find(w)).min();
        let Some(write_at) = first_write else {
            continue;
        };
        checked += 1;
        let name = lines[start].trim();
        let auth_at = body.find("self.verify_auth(");
        assert!(
            auth_at.is_some_and(|a| a < write_at),
            "{name} writes without calling verify_auth first"
        );
    }
    assert!(checked >= 2, "scan found only {checked} writing methods");
}
