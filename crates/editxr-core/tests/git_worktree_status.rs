//! Integration tests for Git/worktree status adapter and workspace isolation (F-016).

use std::path::PathBuf;

use editxr_core::command::{
    AppCommand, FsEvent, OpenLoaded, RpcEnvelope, RpcRequest, WorkerResult, WriteOutcome,
};
use editxr_core::effect::Effect;
use editxr_core::reducer::reduce;
use editxr_core::state::{
    CoreOutcome, DiskIdentity, DocumentKey, EditorState, EffectId, FileGitStatus, GitHead,
    GitState, PathKey, SourceTarget, UpstreamStatus,
};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, AnchorTable, ClientId, DocumentRope, EditOp,
    LogicalPosition, MutationOrigin, Transaction, TransactionId, TransactionMetadata,
};

fn open_doc(state: &mut EditorState, path_str: &str, content: &str) {
    let mut anchors = AnchorTable::new();
    let _ = anchors.insert_anchor(Anchor {
        id: AnchorId("heading_anchor".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });
    let loaded = OpenLoaded {
        document_key: DocumentKey {
            editor_instance_id: 1,
            open_generation: 1,
        },
        path_key: PathKey {
            canonical_path: PathBuf::from(path_str),
            path_generation: 1,
        },
        identity: DiskIdentity {
            len: content.len() as u64,
            modified: None,
            unix_ids: None,
            content_sha256: Some([1; 32]),
        },
        rope: DocumentRope::from_bytes(content.as_bytes()).unwrap(),
        anchors,
        read_only: false,
    };
    let _ = reduce(state, AppCommand::OpenInstalled(Box::new(loaded)));
}

fn make_dirty_edit(state: &mut EditorState, text: &str) {
    let target = SourceTarget {
        document_key: state.document_key.unwrap(),
        path_key: state.path_key.clone().unwrap(),
    };
    let tx = Transaction {
        id: TransactionId("tx-dirty".into()),
        base_revision: state.document.revision(),
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("test-agent".into()),
        },
        ops: vec![EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("heading_anchor".into()),
                affinity: Affinity::After,
            },
            text: text.into(),
        }],
    };
    let _ = reduce(
        state,
        AppCommand::SemanticEdit {
            target,
            transaction: tx,
            anchors: Vec::new(),
        },
    );
}

#[test]
fn git_worktree_status_preserves_single_writer_and_invariants() {
    // F-016-UBI-01: Git/worktree status updates preserve single-writer reducer invariants.
    let mut state = EditorState::default();
    open_doc(&mut state, "/repo/docs/design.md", "Hello World\n");
    let rev_before = state.document.revision();

    let new_git = Box::new(GitState {
        repo_root: Some(PathBuf::from("/repo")),
        worktree_root: Some(PathBuf::from("/repo")),
        worktree_name: None,
        is_linked_worktree: false,
        head: GitHead::Branch("main".to_string()),
        upstream: UpstreamStatus::Synced,
        file_status: FileGitStatus::Clean,
        workspace_id: Some("ws-repo".to_string()),
    });

    let effects = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::GitRefreshed {
            state: new_git.clone(),
        }),
    );

    assert_eq!(effects, [] as [Effect; 0]);
    assert_eq!(state.git, *new_git);
    assert_eq!(state.workspace_id, Some("ws-repo".to_string()));
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(state.last_outcome, Some(CoreOutcome::GitRefreshed(new_git)));
}

#[test]
fn git_status_reflects_buffer_revision_and_workspace_identity() {
    // F-016-UBI-02: User-visible status reflects current buffer revision and workspace identity.
    let mut state = EditorState::default();
    open_doc(&mut state, "/repo/docs/design.md", "Hello World\n");
    state.set_workspace_id(Some("ws-active".to_string()));
    state.git = GitState {
        repo_root: Some(PathBuf::from("/repo")),
        worktree_root: Some(PathBuf::from("/repo")),
        worktree_name: None,
        is_linked_worktree: false,
        head: GitHead::Branch("main".to_string()),
        upstream: UpstreamStatus::Synced,
        file_status: FileGitStatus::Clean,
        workspace_id: Some("ws-active".to_string()),
    };

    // When buffer is clean:
    assert!(state.document.is_clean());
    assert_eq!(
        state.git.compact_status(state.document.is_clean()),
        "main ✓"
    );

    // When buffer is dirty:
    make_dirty_edit(&mut state, "dirty content");
    assert!(!state.document.is_clean());
    // Compact status must immediately reflect dirty state with *
    assert_eq!(
        state.git.compact_status(state.document.is_clean()),
        "main* ✓"
    );
}

#[test]
fn git_metadata_change_triggers_refresh() {
    // F-016-EVT-01: When HEAD/worktree metadata changes, system refreshes Git state.
    let mut state = EditorState::default();
    open_doc(&mut state, "/repo/docs/design.md", "Hello World\n");

    let effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Modified(PathBuf::from("/repo/.git/HEAD"))),
    );

    assert_eq!(
        effects,
        vec![Effect::QueryGit(PathBuf::from("/repo/docs/design.md"))]
    );

    let wt_effects = reduce(
        &mut state,
        AppCommand::FileSystem(FsEvent::Modified(PathBuf::from(
            "/repo/.git/worktrees/wt1/HEAD",
        ))),
    );

    assert_eq!(
        wt_effects,
        vec![Effect::QueryGit(PathBuf::from("/repo/docs/design.md"))]
    );
}

#[test]
fn save_completion_refreshes_git_file_status() {
    // F-016-EVT-02: When save completes, system refreshes file status.
    let mut state = EditorState::default();
    open_doc(&mut state, "/repo/docs/design.md", "Hello World\n");
    state.git = GitState {
        repo_root: Some(PathBuf::from("/repo")),
        worktree_root: Some(PathBuf::from("/repo")),
        worktree_name: None,
        is_linked_worktree: false,
        head: GitHead::Branch("main".to_string()),
        upstream: UpstreamStatus::Synced,
        file_status: FileGitStatus::Modified,
        workspace_id: Some("ws-repo".to_string()),
    };
    let doc_key = state.document_key.unwrap();
    let path_key = state.path_key.clone().unwrap();
    let eff_id = EffectId {
        editor_instance_id: 1,
        open_generation: 1,
        effect_sequence: 1,
    };
    let rev = state.document.revision();

    state.save_flight = Some(editxr_core::state::SaveFlight {
        document_key: doc_key,
        path_key: path_key.clone(),
        effect_id: eff_id,
        snapshot_revision: rev,
    });

    let new_identity = DiskIdentity {
        len: 123,
        modified: None,
        unix_ids: None,
        content_sha256: Some([1; 32]),
    };

    let effects = reduce(
        &mut state,
        AppCommand::Worker(WorkerResult::FileWritten {
            document_key: doc_key,
            path_key,
            effect_id: eff_id,
            snapshot_revision: rev,
            outcome: WriteOutcome::VerifiedWritten(new_identity),
        }),
    );

    assert_eq!(effects, [] as [Effect; 0]);
    assert_eq!(state.git.file_status, FileGitStatus::Clean);
    assert_eq!(
        state.git.compact_status(state.document.is_clean()),
        "main ✓"
    );
}

#[test]
fn untracked_upstream_shows_no_upstream_rather_than_false_sync() {
    // F-016-STA-01: While repository has no upstream, system shows no-upstream rather than false sync status.
    let git = GitState {
        repo_root: Some(PathBuf::from("/repo")),
        worktree_root: Some(PathBuf::from("/repo")),
        worktree_name: None,
        is_linked_worktree: false,
        head: GitHead::Branch("feature-local".to_string()),
        upstream: UpstreamStatus::NoUpstream,
        file_status: FileGitStatus::Clean,
        workspace_id: Some("ws-repo".to_string()),
    };

    let status = git.compact_status(true);
    assert_eq!(status, "feature-local [no upstream]");
    assert!(!status.contains('✓'));
}

#[test]
fn scenario_same_relative_path_in_two_worktrees() {
    // Scenario: Same relative path in two worktrees
    // Given worktree A ("ws-A") and worktree B ("ws-B") both contain "docs/spec.md"
    // And editxr is editing "docs/spec.md" in worktree B ("ws-B")
    // When agent A submits a semantic mutation using workspace_id "ws-A"
    // Then the mutation shall be rejected as a workspace mismatch
    let mut state = EditorState::default();
    open_doc(&mut state, "/repo/docs/spec.md", "Hello World\n");
    state.set_workspace_id(Some("ws-B".to_string()));
    let rev_before = state.document.revision();

    let tx = Transaction {
        id: TransactionId("tx-agent-a".into()),
        base_revision: rev_before,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent-A".into()),
        },
        ops: vec![],
    };

    let effects = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("agent-A".into()),
            request_id: "req-1".into(),
            request: RpcRequest::apply_tx_in_workspace(tx, "ws-A"),
        }),
    );

    assert_eq!(
        state.last_outcome,
        Some(CoreOutcome::WorkspaceMismatch {
            expected: "ws-B".to_string(),
            actual: "ws-A".to_string(),
        })
    );
    assert_eq!(state.document.revision(), rev_before);
    assert_eq!(
        effects,
        vec![Effect::SendRpc {
            client_id: ClientId("agent-A".into()),
            request_id: "req-1".into(),
            body: "{\"error\":{\"code\":1002,\"message\":\"WORKSPACE_MISMATCH\"}}".to_string(),
        }]
    );
}

#[test]
fn scenario_two_agents_and_one_human_use_three_copies_of_same_relative_path() {
    // Scenario: Two agents and one human use three copies of the same relative path
    // Given worktrees A, B, and C each contain "docs/design.md"
    // And Codex is bound to A ("ws-A"), Claude Code is bound to B ("ws-B"), human is editing C ("ws-C")
    // When each agent attempts to mutate its bound document
    // Then no transaction shall target worktree C through editxr unless explicitly rebound to C
    let mut state = EditorState::default();
    open_doc(&mut state, "/repo/docs/design.md", "Hello World\n");
    state.set_workspace_id(Some("ws-C".to_string()));
    let rev_before = state.document.revision();

    // Codex targets ws-A -> rejected on editor bound to ws-C
    let codex_tx = Transaction {
        id: TransactionId("tx-codex".into()),
        base_revision: rev_before,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("codex".into()),
        },
        ops: vec![],
    };
    let codex_effects = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("codex".into()),
            request_id: "c1".into(),
            request: RpcRequest::apply_tx_in_workspace(codex_tx, "ws-A"),
        }),
    );
    assert_eq!(
        codex_effects,
        vec![Effect::SendRpc {
            client_id: ClientId("codex".into()),
            request_id: "c1".into(),
            body: "{\"error\":{\"code\":1002,\"message\":\"WORKSPACE_MISMATCH\"}}".to_string(),
        }]
    );

    // Claude Code targets ws-B -> rejected on editor bound to ws-C
    let claude_tx = Transaction {
        id: TransactionId("tx-claude".into()),
        base_revision: rev_before,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("claude".into()),
        },
        ops: vec![],
    };
    let claude_effects = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("claude".into()),
            request_id: "cl1".into(),
            request: RpcRequest::apply_tx_in_workspace(claude_tx, "ws-B"),
        }),
    );
    assert_eq!(
        claude_effects,
        vec![Effect::SendRpc {
            client_id: ClientId("claude".into()),
            request_id: "cl1".into(),
            body: "{\"error\":{\"code\":1002,\"message\":\"WORKSPACE_MISMATCH\"}}".to_string(),
        }]
    );

    assert_eq!(state.document.revision(), rev_before);
}

#[test]
fn scenario_same_relative_path_cannot_cross_worktrees() {
    // Scenario: Same relative path cannot cross worktrees
    // Given worktree A has workspace_id "ws-A", worktree B has workspace_id "ws-B"
    // And both contain "docs/design.md"
    // And editxr is editing "docs/design.md" in "ws-B"
    // When an agent submits document_apply_transaction with workspace_id "ws-A"
    // Then the request shall fail with 1002 WORKSPACE_MISMATCH
    // And the buffer revision shall not change
    let mut state = EditorState::default();
    open_doc(&mut state, "/repo/docs/design.md", "Hello World\n");
    state.set_workspace_id(Some("ws-B".to_string()));
    let rev_before = state.document.revision();

    let tx = Transaction {
        id: TransactionId("tx-cross".into()),
        base_revision: rev_before,
        metadata: TransactionMetadata::default(),
        origin: MutationOrigin::Agent {
            client_id: ClientId("agent".into()),
        },
        ops: vec![],
    };

    let effects = reduce(
        &mut state,
        AppCommand::Rpc(RpcEnvelope {
            client_id: ClientId("agent".into()),
            request_id: "cross-1".into(),
            request: RpcRequest::apply_tx_in_workspace(tx, "ws-A"),
        }),
    );

    assert_eq!(
        effects,
        vec![Effect::SendRpc {
            client_id: ClientId("agent".into()),
            request_id: "cross-1".into(),
            body: "{\"error\":{\"code\":1002,\"message\":\"WORKSPACE_MISMATCH\"}}".to_string(),
        }]
    );
    assert_eq!(state.document.revision(), rev_before);
}
