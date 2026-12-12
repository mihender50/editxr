//! ATP-01..04: A2A credentials authorize registered sender/token pairs only.

use std::sync::{Arc, RwLock};

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, EditOp};
use editxr_ipc::a2a::A2aBoundaryManager;
use editxr_ipc::protocol::{ApplicationErrorCode, ProtocolError};
use editxr_ipc::service::{EditorControlService, InMemoryControlService};

const TOKEN_A: &str = "credential-for-alpha";
const TOKEN_B: &str = "credential-for-beta";

type Service = Arc<RwLock<InMemoryControlService>>;
type Manager = A2aBoundaryManager<InMemoryControlService>;

fn insert() -> Vec<EditOp> {
    vec![EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "approved α 🦀 ".into(),
    }]
}

fn fixture() -> (Manager, Service) {
    let service = Arc::new(RwLock::new(InMemoryControlService::new(
        "# Original 文書\n",
        Some("workspace".into()),
    )));
    let mut manager = A2aBoundaryManager::new(Arc::clone(&service));
    manager.authorize_agent("alpha", TOKEN_A);
    manager.authorize_agent("beta", TOKEN_B);
    manager
        .delegate_task(
            "alpha",
            Some(TOKEN_A),
            "retained",
            "navigate_document",
            "workspace",
            vec![],
        )
        .unwrap();
    (manager, service)
}

fn denied(error: &ProtocolError) {
    assert_eq!(
        error.code.code(),
        ApplicationErrorCode::CapabilityDenied.code()
    );
    for credential in [TOKEN_A, TOKEN_B, "unknown-credential"] {
        assert!(
            !error.message.contains(credential),
            "credential leaked: {error:?}"
        );
    }
}

fn denied_unchanged(manager: &mut Manager, service: &Service, sender: &str, token: Option<&str>) {
    let tasks = manager.tasks.clone();
    let bindings = manager.bindings.clone();
    let source = service.read().unwrap().document_source().unwrap();
    // Exercise all three routes before asserting, so each negative route is real.
    let auth = manager.verify_auth(sender, token);
    let delegation = manager
        .delegate_task(
            sender,
            token,
            "retained",
            "review_markdown_document",
            "workspace",
            vec![],
        )
        .cloned();
    let mutation = manager.apply_agent_mutation(
        "workspace",
        BufferRevision::INITIAL,
        insert(),
        sender,
        token,
    );
    assert!(
        delegation.is_err() && mutation.is_err(),
        "both routes must deny: delegation={delegation:?}, mutation={mutation:?}"
    );
    denied(&auth.expect_err("unregistered pair must not authenticate"));
    denied(&delegation.expect_err("unregistered pair must not replace a task or binding"));
    denied(&mutation.expect_err("unregistered pair must not mutate the document"));
    assert_eq!(manager.tasks, tasks, "complete task map must be unchanged");
    assert_eq!(
        manager.bindings, bindings,
        "complete binding map must be unchanged"
    );
    assert_eq!(
        service.read().unwrap().document_source().unwrap(),
        source,
        "source bytes, revision and workspace must be unchanged"
    );
}

// traceability: untraced - F-022 dormant-library prerequisite (#414), ATP-01: global token membership is not sender authority.
#[test]
fn cross_agent_token_cannot_verify_auth() {
    let (manager, _) = fixture();
    denied(&manager.verify_auth("alpha", Some(TOKEN_B)).unwrap_err());
    denied(&manager.verify_auth("beta", Some(TOKEN_A)).unwrap_err());
}

// traceability: untraced - F-022 dormant-library prerequisite (#414), ATP-01: cross-pair delegation and mutation preserve complete state.
#[test]
fn cross_agent_token_cannot_delegate_or_mutate() {
    let (mut manager, service) = fixture();
    denied_unchanged(&mut manager, &service, "alpha", Some(TOKEN_B));
    denied_unchanged(&mut manager, &service, "beta", Some(TOKEN_A));
}

// traceability: untraced - F-022 dormant-library prerequisite (#414), ATP-01: a poisoned service sentinel cannot precede authentication denial.
#[test]
fn cross_agent_token_is_denied_before_service_access() {
    let (mut manager, service) = fixture();
    let before = service.read().unwrap().document_source().unwrap();
    let tasks = manager.tasks.clone();
    let bindings = manager.bindings.clone();
    let poisoned = Arc::clone(&service);
    assert!(std::panic::catch_unwind(move || {
        let _guard = poisoned.write().unwrap();
        panic!("service sentinel: any attempted workspace access must fail");
    })
    .is_err());
    let error = manager
        .apply_agent_mutation(
            "workspace",
            BufferRevision::INITIAL,
            insert(),
            "alpha",
            Some(TOKEN_B),
        )
        .unwrap_err();
    denied(&error);
    assert_eq!(manager.tasks, tasks);
    assert_eq!(manager.bindings, bindings);
    assert!(service.is_poisoned());
    let guard = service
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(guard.document_source().unwrap(), before);
}

// traceability: untraced - F-022 dormant-library prerequisite (#414), ATP-03: private pair membership cannot bypass public sender revocation.
#[test]
fn removed_agent_pair_stays_denied() {
    let (mut manager, service) = fixture();
    assert!(manager.authorized_agents.remove("alpha"));
    denied_unchanged(&mut manager, &service, "alpha", Some(TOKEN_A));
}

// traceability: untraced - F-022 dormant-library prerequisite (#414), ATP-03: private pair membership cannot bypass global token revocation.
#[test]
fn removed_global_token_stays_denied() {
    let (mut manager, service) = fixture();
    assert!(manager.valid_tokens.remove(TOKEN_A));
    denied_unchanged(&mut manager, &service, "alpha", Some(TOKEN_A));
}

// traceability: untraced - F-022 dormant-library prerequisite (#414), ATP-02: deliberate sharing, additive credentials and repeated registration work.
#[test]
fn explicit_shared_and_additive_pairs_remain_valid() {
    for (sender, token) in [("alpha", TOKEN_A), ("alpha", TOKEN_B), ("beta", TOKEN_B)] {
        let (mut manager, service) = fixture();
        manager.authorize_agent("alpha", TOKEN_B);
        manager.authorize_agent("alpha", TOKEN_B);
        manager.verify_auth(sender, Some(token)).unwrap();
        let task = manager
            .delegate_task(
                sender,
                Some(token),
                "accepted",
                "navigate_document",
                "workspace",
                vec![],
            )
            .unwrap();
        assert_eq!(task.sender_id, sender);
        assert_eq!(manager.bindings["accepted"].workspace, "workspace");
        let result = manager
            .apply_agent_mutation(
                "workspace",
                BufferRevision::INITIAL,
                insert(),
                sender,
                Some(token),
            )
            .unwrap();
        assert_eq!(result.previous_revision, 0);
        assert_eq!(result.revision, 1);
        assert_eq!(
            service.read().unwrap().document_source().unwrap(),
            (
                "approved α 🦀 # Original 文書\n".into(),
                1,
                "workspace".into()
            )
        );
    }
}

// traceability: untraced - F-022 dormant-library prerequisite (#414), ATP-03: editing the public compatibility sets cannot invent a pair.
#[test]
fn public_memberships_do_not_create_an_authorized_pair() {
    let (mut manager, service) = fixture();
    manager.authorized_agents.insert("manual-sender".into());
    manager.valid_tokens.insert("manual-credential".into());
    denied_unchanged(
        &mut manager,
        &service,
        "manual-sender",
        Some("manual-credential"),
    );
}

// traceability: untraced - F-022 dormant-library prerequisite (#414), ATP-03: missing and unknown credentials preserve all state and stay secret.
#[test]
fn missing_and_unregistered_credentials_change_nothing() {
    let (mut manager, service) = fixture();
    for token in [None, Some(""), Some("unknown-credential")] {
        denied_unchanged(&mut manager, &service, "alpha", token);
    }
}

// traceability: untraced - F-022 dormant-library prerequisite (#414), ATP-01: a borrowed token cannot edit a registered secondary workspace.
#[test]
fn cross_agent_token_preserves_primary_and_registered_worktree() {
    let (mut manager, primary) = fixture();
    let secondary = Arc::new(RwLock::new(InMemoryControlService::new(
        "# Other workspace\n",
        Some("secondary".into()),
    )));
    manager.register_worktree("secondary", Arc::clone(&secondary));
    let primary_before = primary.read().unwrap().document_source().unwrap();
    let secondary_before = secondary.read().unwrap().document_source().unwrap();
    let tasks = manager.tasks.clone();
    let bindings = manager.bindings.clone();
    let delegation = manager
        .delegate_task(
            "alpha",
            Some(TOKEN_B),
            "retained",
            "navigate_document",
            "secondary",
            vec![],
        )
        .cloned();
    let mutation = manager.apply_agent_mutation(
        "secondary",
        BufferRevision::INITIAL,
        insert(),
        "alpha",
        Some(TOKEN_B),
    );
    assert!(
        delegation.is_err() && mutation.is_err(),
        "secondary routes must deny: delegation={delegation:?}, mutation={mutation:?}"
    );
    denied(&delegation.unwrap_err());
    denied(&mutation.unwrap_err());
    assert_eq!(manager.tasks, tasks);
    assert_eq!(manager.bindings, bindings);
    assert_eq!(
        primary.read().unwrap().document_source().unwrap(),
        primary_before
    );
    assert_eq!(
        secondary.read().unwrap().document_source().unwrap(),
        secondary_before
    );
}
