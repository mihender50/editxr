//! Integration tests for Multi-Agent Collision Management (spec §19I, F-025).

#![allow(
    clippy::cast_possible_truncation,
    clippy::match_same_arms,
    clippy::unnecessary_wraps,
    clippy::redundant_closure_for_method_calls,
    clippy::cast_precision_loss,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::doc_markdown,
    clippy::manual_let_else,
    clippy::unused_self,
    clippy::elidable_lifetime_names,
    clippy::uninlined_format_args,
    clippy::format_push_string
)]

use std::sync::{Arc, RwLock};

use editxr_document::{Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp};
use editxr_ipc::collision::{
    ClaimResult, CollisionArbitrator, ProgressThrottler, RequestPriority, SoftClaimManager,
};
use editxr_ipc::protocol::ApplicationErrorCode;
use editxr_ipc::service::{EditorControlService, InMemoryControlService};

fn create_sample_service() -> InMemoryControlService {
    let doc =
        "# Section One\n\nContent for section one.\n\n# Section Two\n\nContent for section two.\n";
    InMemoryControlService::new(doc, Some("ws-collision".into()))
}

#[test]
fn scenario_collision_two_agents_same_block() {
    let mut mgr = SoftClaimManager::new();
    let agent_a = ClientId("agent-alpha".into());
    let agent_b = ClientId("agent-beta".into());

    let res_a = mgr.claim(
        agent_a.clone(),
        "ws-collision",
        &["blk_sec_1".to_string()],
        5000,
        1000,
    );
    assert!(matches!(res_a, ClaimResult::Acquired(_)));

    // Agent B attempts to claim the same block before TTL expires
    let res_b = mgr.claim(
        agent_b,
        "ws-collision",
        &["blk_sec_1".to_string()],
        5000,
        1500,
    );
    match res_b {
        ClaimResult::Contended(contention) => {
            assert_eq!(contention.existing_owner, agent_a);
            assert_eq!(contention.contended_blocks, vec!["blk_sec_1"]);
            assert_eq!(contention.ttl_remaining_ms, 4500);
        }
        ClaimResult::Acquired(_) => panic!("Expected contention on same block"),
    }
}

#[test]
fn scenario_collision_two_agents_separate_blocks() {
    let mut mgr = SoftClaimManager::new();
    let agent_a = ClientId("agent-alpha".into());
    let agent_b = ClientId("agent-beta".into());

    let res_a = mgr.claim(
        agent_a,
        "ws-collision",
        &["blk_sec_1".to_string()],
        5000,
        1000,
    );
    let res_b = mgr.claim(
        agent_b,
        "ws-collision",
        &["blk_sec_2".to_string()],
        5000,
        1000,
    );

    assert!(matches!(res_a, ClaimResult::Acquired(_)));
    assert!(matches!(res_b, ClaimResult::Acquired(_)));
}

#[test]
fn scenario_collision_expired_claim() {
    let mut mgr = SoftClaimManager::new();
    let agent_a = ClientId("agent-alpha".into());
    let agent_b = ClientId("agent-beta".into());

    // Agent A claims with 2000ms TTL at t=1000 (expires at t=3000)
    let res_a = mgr.claim(
        agent_a,
        "ws-collision",
        &["blk_sec_1".to_string()],
        2000,
        1000,
    );
    assert!(matches!(res_a, ClaimResult::Acquired(_)));

    // At t=3500, Agent A's claim is expired. Agent B can claim it.
    let res_b = mgr.claim(
        agent_b.clone(),
        "ws-collision",
        &["blk_sec_1".to_string()],
        2000,
        3500,
    );
    match res_b {
        ClaimResult::Acquired(c) => {
            assert_eq!(c.client_id, agent_b);
        }
        ClaimResult::Contended(_) => panic!("Expected expired claim to be superseded"),
    }
}

#[test]
fn scenario_collision_human_edits_claimed_block() {
    let mut mgr = SoftClaimManager::new();
    let agent_a = ClientId("agent-alpha".into());

    mgr.claim(
        agent_a.clone(),
        "ws-collision",
        &["blk_sec_1".to_string()],
        10_000,
        1000,
    );

    // Human edits blk_sec_1 - human edit immediately evicts agent soft claim
    let evicted = mgr.human_edit("ws-collision", &["blk_sec_1".to_string()]);
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].client_id, agent_a);

    // After human edit, no agent claims remain on blk_sec_1
    assert!(mgr
        .is_claimed_by_other("ws-collision", "blk_sec_1", &agent_a, 2000)
        .is_none());
}

#[test]
fn scenario_collision_conflict_reports_changed_ids() {
    let mut arb = CollisionArbitrator::new();
    let agent_a = ClientId("agent-alpha".into());

    let err = arb
        .arbitrate_transaction(
            &agent_a,
            "ws-collision",
            BufferRevision::from_u64(0),
            &["blk_sec_1".to_string()],
            BufferRevision::from_u64(1),
            "ws-collision",
            &["blk_sec_1".to_string()],
            false,
            1000,
        )
        .expect_err("Expected collision error");

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::RevisionConflict.code()
    );
    assert!(err.message.contains("blk_sec_1"));
    assert!(err.message.contains("modified since expected revision"));
    let data = err.data.expect("collision error carries structured data");
    assert_eq!(
        data.serialize(),
        r#"{"expected_revision":0,"actual_revision":1,"conflicting_blocks":["blk_sec_1"]}"#
    );
}

#[test]
fn scenario_collision_agent_emits_high_volume_progress() {
    let mut throttler = ProgressThrottler::new();
    let agent_a = ClientId("agent-flood".into());

    // First progress report at t=1000 is emitted
    assert!(throttler.should_emit(&agent_a, 1000, 50));

    // Rapid reports within 50ms window are throttled/coalesced
    for t in 1001..1049 {
        assert!(!throttler.should_emit(&agent_a, t, 50));
    }
    assert_eq!(throttler.coalesced_count(&agent_a), 48);

    // At t=1055 (> 50ms interval), the next report is emitted
    assert!(throttler.should_emit(&agent_a, 1055, 50));
}

#[test]
fn scenario_collision_deterministic_serialization_of_simultaneous_requests() {
    let mut arb = CollisionArbitrator::new();
    let agent_1 = ClientId("agent-1".into());
    let agent_2 = ClientId("agent-2".into());
    let human = ClientId("human-user".into());

    // Enqueue agent 1, agent 2, then human
    arb.enqueue_request(
        agent_1.clone(),
        "ws-collision",
        RequestPriority::Agent,
        "agent 1 op",
    );
    arb.enqueue_request(
        agent_2.clone(),
        "ws-collision",
        RequestPriority::Agent,
        "agent 2 op",
    );
    arb.enqueue_request(
        human.clone(),
        "ws-collision",
        RequestPriority::Human,
        "human keypress",
    );

    // Human request is prioritized to the front of queue
    let req1 = arb.pop_next_request().expect("first request");
    assert_eq!(req1.client_id, human);
    assert_eq!(req1.priority, RequestPriority::Human);

    // Remaining requests process in FIFO order
    let req2 = arb.pop_next_request().expect("second request");
    assert_eq!(req2.client_id, agent_1);

    let req3 = arb.pop_next_request().expect("third request");
    assert_eq!(req3.client_id, agent_2);
}

#[test]
fn scenario_collision_background_systems_cannot_steal_focus() {
    let mut arb = CollisionArbitrator::new();

    // Human has focus by default
    assert!(!arb.can_steal_focus(false));
    assert!(arb.can_steal_focus(true));

    // Release human focus explicitly
    arb.set_human_focus(false);
    assert!(arb.can_steal_focus(false));
}

#[test]
fn scenario_collision_dirty_conflict_outranks_agent_transaction() {
    let mut arb = CollisionArbitrator::new();
    let agent = ClientId("agent-edit".into());

    // Mark external dirty conflict active (modal active)
    arb.set_dirty_conflict(true);

    let err = arb
        .arbitrate_transaction(
            &agent,
            "ws-collision",
            BufferRevision::INITIAL,
            &["blk_1".to_string()],
            BufferRevision::INITIAL,
            "ws-collision",
            &[],
            false,
            1000,
        )
        .expect_err("Dirty conflict must reject agent transaction");

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::ConflictModalActive.code()
    );
}

#[test]
fn scenario_collision_two_agents_and_one_human_use_three_copies_of_the_same_relative_path() {
    let mut arb = CollisionArbitrator::new();
    let agent_1 = ClientId("agent-1".into());
    let agent_2 = ClientId("agent-2".into());

    // Agent 1 claims doc.md in ws-1
    let res1 = arb
        .claims_mut()
        .claim(agent_1, "ws-1", &["doc.md#intro".to_string()], 5000, 1000);
    assert!(matches!(res1, ClaimResult::Acquired(_)));

    // Agent 2 claims doc.md in ws-2 - completely distinct workspace, no collision
    let res2 = arb
        .claims_mut()
        .claim(agent_2, "ws-2", &["doc.md#intro".to_string()], 5000, 1000);
    assert!(matches!(res2, ClaimResult::Acquired(_)));

    // Human edits doc.md in ws-3 - no impact on ws-1 or ws-2 claims
    let evicted = arb
        .claims_mut()
        .human_edit("ws-3", &["doc.md#intro".to_string()]);
    assert_eq!(evicted, [] as [editxr_ipc::collision::IntentClaim; 0]);
}

#[test]
fn scenario_collision_input_remains_responsive() {
    let mut arb = CollisionArbitrator::new();
    let agent = ClientId("heavy-agent".into());
    let human = ClientId("human".into());

    // Enqueue 50 background agent tasks
    for i in 0..50 {
        arb.enqueue_request(
            agent.clone(),
            "ws-collision",
            RequestPriority::Agent,
            &format!("batch op {i}"),
        );
    }

    // Interactive human keystroke arrives
    arb.enqueue_request(
        human.clone(),
        "ws-collision",
        RequestPriority::Human,
        "human character input",
    );

    // Human request is immediately available at the front
    let next = arb.pop_next_request().expect("request");
    assert_eq!(next.client_id, human);
    assert_eq!(next.priority, RequestPriority::Human);
}

#[test]
fn collision_preserves_canonical_source_and_single_writer() {
    // F-025-UBI-01
    let service = Arc::new(RwLock::new(create_sample_service()));
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "// comment\n".into(),
    };

    // Single-writer commit preserves single-writer invariant
    let mut guard = service.write().unwrap();
    let res = guard
        .document_apply_transaction(
            "ws-collision",
            BufferRevision::INITIAL,
            vec![op],
            ClientId("arb".into()),
        )
        .unwrap();

    assert_eq!(res.revision, 1);
    let (source, rev, _) = guard.document_source().unwrap();
    assert!(source.contains("// comment\n"));
    assert_eq!(rev, 1);
}

#[test]
fn collision_user_visible_state_consistent_with_revision_and_workspace() {
    // F-025-UBI-02
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut arb = CollisionArbitrator::new();
    let agent = ClientId("agent-vis".into());

    let res = arb.arbitrate_transaction(
        &agent,
        "ws-collision",
        BufferRevision::INITIAL,
        &["blk_sec_1".to_string()],
        BufferRevision::INITIAL,
        "ws-collision",
        &[],
        false,
        1000,
    );
    assert!(res.is_ok());

    let guard = service.read().unwrap();
    let info = guard.editor_info().unwrap();
    assert_eq!(info.workspace_id, "ws-collision");
    assert_eq!(info.revision, 0);
}

#[test]
fn collision_agent_announces_intent_records_expiring_claim() {
    // F-025-EVT-01
    let mut mgr = SoftClaimManager::new();
    let agent = ClientId("agent-intent".into());

    let res = mgr.claim(
        agent.clone(),
        "ws-collision",
        &["sec_1".to_string()],
        3000,
        1000,
    );
    match res {
        ClaimResult::Acquired(claim) => {
            assert_eq!(claim.client_id, agent);
            assert_eq!(claim.ttl_remaining(2000), 2000);
            assert!(!claim.is_expired(2000));
            assert!(claim.is_expired(4001));
        }
        ClaimResult::Contended(_) => panic!("Expected claim acquisition"),
    }
}

#[test]
fn collision_stale_transaction_rejects_with_precise_collision_metadata() {
    // F-025-EVT-02
    let mut arb = CollisionArbitrator::new();
    let agent = ClientId("agent-stale".into());

    let err = arb
        .arbitrate_transaction(
            &agent,
            "ws-collision",
            BufferRevision::INITIAL,
            &["blk_shared".to_string()],
            BufferRevision::from_u64(3),
            "ws-collision",
            &["blk_shared".to_string(), "blk_other".to_string()],
            false,
            2000,
        )
        .expect_err("Expected collision");

    assert_eq!(
        err.code.code(),
        ApplicationErrorCode::RevisionConflict.code()
    );
    assert!(err.message.contains("blk_shared"));
}

#[test]
fn collision_expired_claim_removed_automatically() {
    // F-025-STA-01
    let mut mgr = SoftClaimManager::new();
    let agent = ClientId("agent-exp".into());

    mgr.claim(
        agent.clone(),
        "ws-collision",
        &["blk_temp".to_string()],
        1000,
        100,
    );
    assert_eq!(mgr.claims_for_client(&agent, 500).len(), 1);

    // Prune at t=1200
    let removed = mgr.prune_expired(1200);
    assert_eq!(removed, 1);
    assert_eq!(mgr.claims_for_client(&agent, 1200).len(), 0);
}

#[test]
fn collision_crashed_agent_claims_do_not_block_future_edits() {
    // F-025-UNW-01
    let mut arb = CollisionArbitrator::new();
    let dead_agent = ClientId("crashed-agent".into());
    let next_agent = ClientId("alive-agent".into());

    // Dead agent acquired a claim with 1000ms TTL at t=100
    arb.claims_mut().claim(
        dead_agent,
        "ws-collision",
        &["blk_critical".to_string()],
        1000,
        100,
    );

    // At t=2000, dead agent has crashed and abandoned claim.
    // New agent or human can arbitrate without being blocked.
    let res = arb.arbitrate_transaction(
        &next_agent,
        "ws-collision",
        BufferRevision::INITIAL,
        &["blk_critical".to_string()],
        BufferRevision::INITIAL,
        "ws-collision",
        &[],
        false,
        2000,
    );
    assert!(res.is_ok());
}

// traceability: untraced - supplemental F-025-EVT-02 / CB-COLLISION-INTERSECTION-01 coverage; slice forbids manifest edits (EX-1350).
#[test]
fn cb_collision_metadata_is_exact_multi_target_intersection() {
    use editxr_ipc::json::JsonValue;
    use std::collections::BTreeSet;

    fn valid_metadata(data: &JsonValue) -> bool {
        let Some(blocks) = data.get("conflicting_blocks").and_then(JsonValue::as_array) else {
            return false;
        };
        let ids: BTreeSet<_> = blocks.iter().filter_map(JsonValue::as_str).collect();
        data.get("expected_revision").and_then(JsonValue::as_u64) == Some(3)
            && data.get("actual_revision").and_then(JsonValue::as_u64) == Some(7)
            && blocks.len() == 2
            && ids == BTreeSet::from(["overlap_a", "overlap_b"])
    }

    let permutations = [
        (
            ["untouched_target", "overlap_a", "overlap_b"],
            ["unrelated_change", "overlap_b", "overlap_a"],
        ),
        (
            ["overlap_b", "untouched_target", "overlap_a"],
            ["overlap_a", "unrelated_change", "overlap_b"],
        ),
        (
            ["overlap_a", "overlap_b", "untouched_target"],
            ["overlap_b", "overlap_a", "unrelated_change"],
        ),
    ];
    for (targets, modified) in permutations {
        let mut arb = CollisionArbitrator::new();
        let agent = ClientId("agent-intersection".into());
        let err = arb
            .arbitrate_transaction(
                &agent,
                "ws-collision",
                BufferRevision::from_u64(3),
                &targets.map(String::from),
                BufferRevision::from_u64(7),
                "ws-collision",
                &modified.map(String::from),
                false,
                1000,
            )
            .expect_err("stale overlapping transaction must conflict");
        assert_eq!(
            err.code.code(),
            ApplicationErrorCode::RevisionConflict.code()
        );
        let data = err.data.expect("collision carries structured metadata");
        assert!(valid_metadata(&data), "actual metadata: {data:?}");

        // Test-local corrupted-result controls use the very same oracle as the real call.
        for (fault, ids) in [
            ("all targets", targets.to_vec()),
            ("all changed IDs", modified.to_vec()),
            (
                "only first overlap",
                vec![modified
                    .into_iter()
                    .find(|id| targets.contains(id))
                    .unwrap()],
            ),
        ] {
            let mut corrupted = data.clone();
            let JsonValue::Object(fields) = &mut corrupted else {
                panic!("metadata object")
            };
            fields
                .iter_mut()
                .find(|(key, _)| key == "conflicting_blocks")
                .unwrap()
                .1 = JsonValue::Array(
                ids.into_iter()
                    .map(|id| JsonValue::String(id.into()))
                    .collect(),
            );
            assert!(
                !valid_metadata(&corrupted),
                "accepted {fault}: {corrupted:?}"
            );
        }
        let mut swapped = data.clone();
        let JsonValue::Object(fields) = &mut swapped else {
            panic!("metadata object")
        };
        for (key, value) in fields {
            if key == "expected_revision" {
                *value = JsonValue::Number(7.0);
            }
            if key == "actual_revision" {
                *value = JsonValue::Number(3.0);
            }
        }
        assert!(!valid_metadata(&swapped), "accepted swapped revisions");
    }
}
