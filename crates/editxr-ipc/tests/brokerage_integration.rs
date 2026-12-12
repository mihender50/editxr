//! Integration tests for Agent Context Brokerage (spec §19H, F-024).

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
use editxr_ipc::brokerage::{BlockLookupResult, ContextBroker, ContextCompleteness};
use editxr_ipc::service::{EditorControlService, InMemoryControlService};

fn create_sample_service() -> InMemoryControlService {
    let doc = "# Architecture Overview\n\nHigh-level system design.\n\n## Data Pipeline\n\nStream processing details.\n\n### Ingestion\n\nIngestion workers.\n\n## Storage Layer\n\nDistributed storage.\n";
    InMemoryControlService::new(doc, Some("ws-brokerage".into()))
}

#[test]
fn scenario_brokerage_outline_only() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(service, "ws-brokerage");

    let outline = broker.get_outline().expect("outline retrieved");
    assert_eq!(outline.headings.len(), 4);
    assert_eq!(
        outline.descriptor.completeness,
        ContextCompleteness::OutlineOnly
    );
    assert_eq!(outline.descriptor.workspace, "ws-brokerage");
    assert_eq!(outline.descriptor.revision, BufferRevision::INITIAL);
    assert!(!outline.descriptor.is_truncated);

    // Headings exist, but full body text is omitted
    assert_eq!(outline.headings[0].title, "Architecture Overview");
    assert_eq!(outline.headings[1].title, "Data Pipeline");
}

#[test]
fn scenario_brokerage_get_one_block() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(service, "ws-brokerage");

    let res = broker.get_block("blk_head_0").expect("block retrieved");
    match res {
        BlockLookupResult::Found {
            block_id,
            content,
            descriptor,
        } => {
            assert_eq!(block_id, "blk_head_0");
            assert!(content.contains("Architecture Overview"));
            assert_eq!(descriptor.completeness, ContextCompleteness::Exact);
            assert_eq!(descriptor.revision, BufferRevision::INITIAL);
            assert_eq!(descriptor.workspace, "ws-brokerage");
        }
        BlockLookupResult::Invalidated { .. } => {
            panic!("Expected block to be found");
        }
    }
}

#[test]
fn scenario_brokerage_get_bounded_neighborhood() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(service, "ws-brokerage");
    // "## Data Pipeline" is on source line 4 (blk_head_<line>), not index 1.
    let center = broker
        .get_outline()
        .expect("outline")
        .headings
        .into_iter()
        .find(|heading| heading.title == "Data Pipeline")
        .expect("Data Pipeline heading")
        .block_id;

    // Query neighborhood around second heading (radius 1, generous byte budget)
    let neighborhood = broker
        .get_bounded_neighborhood(&center, 1, 1024)
        .expect("neighborhood retrieved");

    assert_eq!(neighborhood.center_block_id, center);
    assert_eq!(
        neighborhood.descriptor.completeness,
        ContextCompleteness::BoundedNeighborhood
    );
    assert!(!neighborhood.descriptor.is_truncated);
    assert!(neighborhood.included_blocks.len() >= 2);
    assert!(neighborhood.content.contains("Data Pipeline"));
}

#[test]
fn scenario_brokerage_changes_since_revision() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(Arc::clone(&service), "ws-brokerage");

    // Initial check at rev 0 gives 0 changes
    let initial_changes = broker
        .get_changes_since(BufferRevision::INITIAL)
        .expect("changes since 0");
    assert_eq!(initial_changes.current_revision, BufferRevision::INITIAL);
    assert_eq!(initial_changes.changed_blocks.len(), 0);

    // Apply mutation
    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "# New Header\n\n".into(),
    };
    service
        .write()
        .unwrap()
        .document_apply_transaction(
            "ws-brokerage",
            BufferRevision::INITIAL,
            vec![op],
            ClientId("test".into()),
        )
        .unwrap();

    // Query changes since revision 0
    let changes = broker
        .get_changes_since(BufferRevision::INITIAL)
        .expect("changes since rev 0");
    assert_eq!(changes.current_revision, BufferRevision::from_u64(1));
    assert_ne!(changes.changed_blocks, [] as [std::string::String; 0]);
    assert!(changes.summary.contains("Changes between revision 0 and 1"));
}

#[test]
fn scenario_brokerage_truncated_response() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(service, "ws-brokerage");

    // Request neighborhood with strict budget of only 20 bytes
    let res = broker
        .get_bounded_neighborhood("blk_head_0", 2, 20)
        .expect("retrieved truncated");

    // F-024-UNW-01: Explicitly marked as truncated instead of silent dropping
    assert!(res.descriptor.is_truncated);
    assert_eq!(res.descriptor.completeness, ContextCompleteness::Truncated);
    assert!(res.content.len() <= 20);
}

#[test]
fn scenario_brokerage_invalidated_block_id() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut broker = ContextBroker::new(service, "ws-brokerage");

    broker.record_invalidated_block(
        "blk_deleted_123",
        "Paragraph was merged into adjacent list item during table normalization",
    );

    let res = broker.get_block("blk_deleted_123").expect("lookup");
    match res {
        BlockLookupResult::Invalidated {
            block_id,
            reason,
            suggested_rediscovery_path,
        } => {
            assert_eq!(block_id, "blk_deleted_123");
            assert!(reason.contains("table normalization"));
            assert!(suggested_rediscovery_path.contains("Query document_outline"));
        }
        BlockLookupResult::Found { .. } => {
            panic!("Expected block to be reported as invalidated");
        }
    }
}

#[test]
fn scenario_brokerage_agent_asks_for_document_outline() {
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(service, "ws-brokerage");

    let outline = broker.get_outline().unwrap();
    assert_ne!(
        outline.headings,
        [] as [editxr_ipc::service::OutlineHeading; 0]
    );
    assert_eq!(
        outline.descriptor.completeness,
        ContextCompleteness::OutlineOnly
    );
}

#[test]
fn brokerage_preserves_canonical_source_and_single_writer() {
    // F-024-UBI-01
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(Arc::clone(&service), "ws-brokerage");

    let initial_info = service.read().unwrap().editor_info().unwrap();
    assert_eq!(initial_info.revision, 0);

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "Prefix: ".into(),
    };
    service
        .write()
        .unwrap()
        .document_apply_transaction(
            "ws-brokerage",
            BufferRevision::INITIAL,
            vec![op],
            ClientId("writer".into()),
        )
        .unwrap();

    let outline = broker.get_outline().unwrap();
    assert_eq!(outline.descriptor.revision, BufferRevision::from_u64(1));
}

#[test]
fn brokerage_user_visible_state_consistent_with_revision_and_workspace() {
    // F-024-UBI-02
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(service, "ws-brokerage");

    let outline = broker.get_outline().unwrap();
    assert_eq!(outline.descriptor.workspace, "ws-brokerage");
    assert_eq!(outline.descriptor.revision, BufferRevision::INITIAL);
}

#[test]
fn brokerage_outline_returns_structural_metadata_without_full_source() {
    // F-024-EVT-01
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(service, "ws-brokerage");

    let outline = broker.get_outline().unwrap();
    assert_eq!(
        outline.descriptor.completeness,
        ContextCompleteness::OutlineOnly
    );
    // Structural metadata headings exist
    assert!(outline
        .headings
        .iter()
        .any(|h| h.title == "Architecture Overview"));
}

// mutant: M416-service-block-lookup-contract - allow post-heading or noncanonical blk_line IDs.
// traceability: F-024-EVT-01 - dispatcher lookup preserves a nonzero outline heading identity.
#[test]
fn brokerage_get_block_resolves_a_heading_after_a_preamble_line() {
    let service = InMemoryControlService::new("intro\n# H\nbody\n", Some("ws-brokerage".into()));
    let preamble = service
        .document_get_block("blk_line_0")
        .expect("the preamble source line resolves");
    assert_eq!(preamble.kind, "paragraph");
    assert_eq!(preamble.content, "intro\n");

    let block = service
        .document_get_block("blk_head_1")
        .expect("the second source line heading resolves through the service");

    assert_eq!(block.block_id, "blk_head_1");
    assert_eq!(block.kind, "heading");
    assert_eq!(block.content, "# H\n");
    assert_eq!(block.workspace_id, "ws-brokerage");

    assert!(service.document_get_block("blk_line_2").is_err());
    assert!(service.document_get_block("blk_line_00").is_err());
}

#[test]
fn brokerage_changes_since_returns_bounded_changed_blocks() {
    // F-024-EVT-02
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(Arc::clone(&service), "ws-brokerage");

    let op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("start".into()),
            affinity: Affinity::After,
        },
        text: "New: ".into(),
    };
    service
        .write()
        .unwrap()
        .document_apply_transaction(
            "ws-brokerage",
            BufferRevision::INITIAL,
            vec![op],
            ClientId("a".into()),
        )
        .unwrap();

    let changes = broker.get_changes_since(BufferRevision::INITIAL).unwrap();
    assert_eq!(changes.current_revision, BufferRevision::from_u64(1));
    assert_ne!(changes.changed_blocks, [] as [std::string::String; 0]);
}

#[test]
fn brokerage_invalidated_block_returns_rediscovery_path() {
    // F-024-STA-01
    let service = Arc::new(RwLock::new(create_sample_service()));
    let mut broker = ContextBroker::new(service, "ws-brokerage");

    broker.record_invalidated_block("blk_old", "deleted");
    let res = broker.get_block("blk_old").unwrap();
    if let BlockLookupResult::Invalidated {
        suggested_rediscovery_path,
        ..
    } = res
    {
        assert!(suggested_rediscovery_path.contains("document_outline"));
    } else {
        panic!("Expected Invalidated");
    }
}

#[test]
fn brokerage_exceeding_bound_truncates_explicitly() {
    // F-024-UNW-01
    let service = Arc::new(RwLock::new(create_sample_service()));
    let broker = ContextBroker::new(service, "ws-brokerage");

    let res = broker
        .get_bounded_neighborhood("blk_head_0", 3, 10)
        .unwrap();
    assert!(res.descriptor.is_truncated);
    assert_eq!(res.descriptor.completeness, ContextCompleteness::Truncated);
}
