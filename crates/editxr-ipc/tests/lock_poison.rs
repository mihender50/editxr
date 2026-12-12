//! A panic under a shared lock must not take every later caller down with it
//! (editxr #255).
//!
//! Each test poisons a lock from a thread that panics while holding it, then
//! asserts that the next caller still gets a real result. The poisoned
//! `InMemoryControlService` is intact: the panic is in the test thread, not
//! in the service, so recovering the guard is sound here.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::thread;

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, EditOp};
use editxr_ipc::capability::CapabilityPolicy;
use editxr_ipc::codex::{
    CodexHarnessAdapter, CodexProtocolVersion, CodexThreadId, SUPPORTED_CODEX_PROTOCOL_VERSION,
};
use editxr_ipc::limits::Limits;
use editxr_ipc::service::InMemoryControlService;
use editxr_ipc::session::ConcurrentSessionManager;

fn sample_service() -> InMemoryControlService {
    InMemoryControlService::new("# Poison\n\nBody.\n", Some("ws-test".into()))
}

/// Poisons `lock` by panicking in a thread that holds its write guard.
fn poison_rwlock(lock: &Arc<RwLock<InMemoryControlService>>) {
    let held = Arc::clone(lock);
    let joined = thread::spawn(move || {
        let _guard = held.write().unwrap();
        panic!("poisoning the lock on purpose");
    })
    .join();
    assert!(joined.is_err(), "the poisoning thread must have panicked");
    assert!(lock.is_poisoned(), "the lock must now be poisoned");
}

// traceability: untraced - editxr #255 poisoned RwLock must not cascade (session read path)
#[test]
fn session_read_request_succeeds_after_the_service_lock_is_poisoned() {
    let manager = ConcurrentSessionManager::new(
        sample_service(),
        Limits::default(),
        CapabilityPolicy::default(),
    );
    poison_rwlock(manager.service_lock());

    let mut client = manager.connect_client().expect("client");
    let resp = client
        .handle_text(r#"{"jsonrpc":"2.0","id":1,"method":"editor.info","params":{}}"#)
        .expect("a response, not a panic");
    assert!(resp.contains("ws-test"), "got: {resp}");
}

// traceability: untraced - editxr #255 poisoned RwLock must not cascade (session write path)
#[test]
fn session_mutation_succeeds_after_the_service_lock_is_poisoned() {
    let manager = ConcurrentSessionManager::new(
        sample_service(),
        Limits::default(),
        CapabilityPolicy::default(),
    );
    poison_rwlock(manager.service_lock());

    let mut client = manager.connect_client().expect("client");
    let req = r#"{"jsonrpc":"2.0","id":2,"method":"document.apply_transaction","params":{"workspace_id":"ws-test","expected_revision":0,"operations":[{"op":"insert_text","at":{"anchor_id":"start","affinity":"after"},"text":"A"}]}}"#;
    let resp = client.handle_text(req).expect("a response, not a panic");
    assert!(resp.contains("\"revision\":1"), "got: {resp}");
}

// traceability: untraced - editxr #255 poisoned RwLock must not cascade (codex read path)
#[test]
fn codex_query_succeeds_after_the_service_lock_is_poisoned() {
    let service = Arc::new(RwLock::new(sample_service()));
    let adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );
    poison_rwlock(&service);

    let info = adapter.query_editor_info().expect("info, not a panic");
    assert_eq!(info.workspace_id, "ws-test");
}

// traceability: untraced - editxr #255 poisoned RwLock must not cascade (codex write path)
#[test]
fn codex_mutation_succeeds_after_the_service_lock_is_poisoned() {
    let service = Arc::new(RwLock::new(sample_service()));
    let mut adapter = CodexHarnessAdapter::new(
        Arc::clone(&service),
        CodexProtocolVersion(SUPPORTED_CODEX_PROTOCOL_VERSION),
    );
    let thread_id = CodexThreadId("th-poison".into());
    let worktree = PathBuf::from("/repo/worktree-a");
    adapter.create_thread(thread_id.clone(), Some(worktree.clone()));
    poison_rwlock(&service);

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "after poison: ".into(),
    };
    let result = adapter
        .apply_semantic_mutation(&thread_id, &worktree, BufferRevision::INITIAL, vec![op])
        .expect("mutation, not a panic");
    assert_eq!(result.revision, 1);
}
