//! In-process witnesses for the remaining F-025 collision-gate behavior.
//! The protected release-binary witnesses and reachability mapping are handled
//! by the paired protected-path completion row.

use editxr_document::{BufferRevision, ClientId};
use editxr_ipc::collision::{CollisionArbitrator, ProgressThrottler};
use editxr_ipc::protocol::ApplicationErrorCode;

// traceability: untraced - test-only witness; protected F-025 mapping is deferred to r1067-417-f025-completes (EX-417)
#[test]
fn r1066_417_f025_01_progress_burst_is_throttled() {
    let mut throttler = ProgressThrottler::new();
    let flooding_client = ClientId("agent-flooding".into());
    let other_client = ClientId("agent-other".into());
    let interval_ms = 50;

    assert!(throttler.should_emit(&flooding_client, 1_000, interval_ms));
    for now_ms in 1_001..1_050 {
        assert!(
            !throttler.should_emit(&flooding_client, now_ms, interval_ms),
            "flooding client report at {now_ms} must be coalesced"
        );
    }
    assert_eq!(throttler.coalesced_count(&flooding_client), 49);

    assert!(
        throttler.should_emit(&other_client, 1_001, interval_ms),
        "one client's burst must not consume another client's emission slot"
    );
    assert!(!throttler.should_emit(&other_client, 1_002, interval_ms));
    assert_eq!(throttler.coalesced_count(&other_client), 1);

    assert!(throttler.should_emit(&flooding_client, 1_050, interval_ms));
    assert_eq!(throttler.coalesced_count(&flooding_client), 0);
    assert!(!throttler.should_emit(&flooding_client, 1_051, interval_ms));
}

// traceability: untraced - test-only witness; protected F-025 mapping is deferred to r1067-417-f025-completes (EX-417)
#[test]
fn r1066_417_f025_02_dirty_conflict_outranks_collision_detail() {
    let mut arbitrator = CollisionArbitrator::new();
    let agent = ClientId("agent-stale-overlap".into());
    arbitrator.set_dirty_conflict(true);

    let error = arbitrator
        .arbitrate_transaction(
            &agent,
            "workspace",
            BufferRevision::from_u64(0),
            &["changed-anchor".to_owned()],
            BufferRevision::from_u64(2),
            "workspace",
            &["changed-anchor".to_owned()],
            false,
            10_000,
        )
        .expect_err("dirty conflict must refuse before stale collision detail is produced");

    assert_eq!(
        error.code.code(),
        ApplicationErrorCode::ConflictModalActive.code()
    );
    assert!(
        error.data.is_none(),
        "dirty refusal must not expose collision metadata"
    );
    assert!(error.message.contains("unsaved conflicting modifications"));
    assert!(!error.message.contains("changed-anchor"));
}
