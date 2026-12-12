//! Multi-agent collision gate in front of `document.apply_transaction` (spec §19I.3, F-025).
//!
//! The reducer already refuses a stale `expected_revision`, but it cannot say
//! which blocks collided. This gate keeps a bounded log of the anchors that
//! agent commits touched and, for a stale request, asks the
//! [`CollisionArbitrator`] whether the request's anchors intersect the changed
//! ones. If so the refusal names them, so the agent can re-read precisely.
//!
//! Commits with no recorded anchors (human keystrokes, evicted log entries)
//! are invisible here: those requests still get the reducer's plain
//! `REVISION_CONFLICT`. The gate only adds detail and never accepts a request
//! the reducer would refuse. Advisory intents are kept separately, expire on
//! subsequent intent requests and never block an authorized transaction. Before
//! each host request, document/workspace changes or an unrecorded revision
//! invalidate the session intents and remembered write detail.

use std::collections::{BTreeSet, VecDeque};
use std::time::Instant;

use editxr_document::{BufferRevision, ClientId, EditOp, Transaction, MAX_OPS_PER_TRANSACTION};
use editxr_ipc::{
    ClaimResult, CollisionArbitrator, ErrorCode, IntentClaim, JsonRpcErrorCode, JsonValue,
    ProtocolError, SoftClaimManager,
};

/// Agent commits remembered for collision detection; the oldest is evicted first.
pub(crate) const MAX_WRITE_LOG: usize = 256;
/// Global advisory-slot cap across all active clients. Advisory intents never grant write authority.
const MAX_LIVE_INTENTS: usize = 256;
/// Per-`ClientId` advisory-intent cap (keyed on `ClientId`, not per person or connection family).
const MAX_CLIENT_INTENTS: usize = 16;
/// Per-client live IPC progress reports are emitted at most once per 50 ms window.
const INTENT_PROGRESS_THROTTLE_MS: u64 = 50;
/// JSON-RPC 2.0 server error code for advisory intent capacity exhaustion.
/// `JsonRpcErrorCode::InvalidParams` covers `-32602`, while `ApplicationErrorCode`
/// uses positive domain codes (`1001..=1010`) and `JsonRpcErrorCode` has no `-32000` variant.
const INTENT_CAPACITY_ERROR_CODE: ErrorCode = ErrorCode::Custom(-32000);

/// Anchor IDs a transaction names, deduplicated and ordered. At most
/// `MAX_OPS_PER_TRANSACTION` operations can commit, so only those are read.
pub(crate) fn transaction_anchor_ids(transaction: &Transaction) -> BTreeSet<&str> {
    transaction
        .ops
        .iter()
        .take(MAX_OPS_PER_TRANSACTION)
        .flat_map(|op| match op {
            EditOp::InsertText { at, .. } => [Some(at.anchor_id.0.as_str()), None],
            EditOp::DeleteRange { range } | EditOp::ReplaceRange { range, .. } => [
                Some(range.start.anchor_id.0.as_str()),
                Some(range.end.anchor_id.0.as_str()),
            ],
            _ => [None, None],
        })
        .flatten()
        .collect()
}

pub(crate) struct CollisionGate {
    arbitrator: CollisionArbitrator,
    /// `(revision after the commit, anchors it named)`, oldest first.
    writes: VecDeque<(u64, Vec<String>)>,
    history_floor: u64,
    started: Instant,
    // Advisory announcements are deliberately separate from the arbitrator's
    // legacy claim-based refusal: an intent never reserves write permission.
    claims: SoftClaimManager,
    // Live claims mirror manager ownership, allowing bounded renewal replacement.
    claim_expiries: Vec<IntentClaim>,
    workspace: Option<String>,
    observed: Option<(Option<editxr_core::state::DocumentKey>, u64)>,
}

impl CollisionGate {
    pub(crate) fn new() -> Self {
        Self {
            arbitrator: CollisionArbitrator::new(),
            writes: VecDeque::new(),
            history_floor: 0,
            started: Instant::now(),
            claims: SoftClaimManager::new(),
            claim_expiries: Vec::new(),
            workspace: None,
            observed: None,
        }
    }

    /// Human edits, undo/redo, reload and opening another document invalidate
    /// advisory intents and recorded collision detail. Revision checks remain
    /// authoritative; unknown intervening edits receive the plain refusal.
    pub(crate) fn reconcile(
        &mut self,
        document: Option<editxr_core::state::DocumentKey>,
        workspace: Option<&str>,
        revision: u64,
    ) {
        if self
            .observed
            .is_none_or(|seen| seen != (document, revision))
            || self.workspace.as_deref() != workspace
        {
            self.writes.clear();
            self.history_floor = revision;
            self.claims = SoftClaimManager::new();
            self.claim_expiries.clear();
        }
        self.observed = Some((document, revision));
        self.workspace = workspace.map(str::to_owned);
    }

    pub(crate) fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// At most 256 live advisory announcements globally (`MAX_LIVE_INTENTS`), each
    /// ingress-bounded to 256 identifiers. Each `ClientId` (not person or connection
    /// family) has at most 16 distinct intents (`MAX_CLIENT_INTENTS`); an identical
    /// anchor set renews its existing slot even at capacity. Intents remain strictly
    /// advisory and never grant write authority. Pruning is lazy at each request,
    /// including at the exact expiry instant.
    pub(crate) fn claim(
        &mut self,
        client: &ClientId,
        workspace: &str,
        anchors: &[String],
        ttl_ms: u64,
        now_ms: u64,
    ) -> String {
        if !(1..=256).contains(&anchors.len()) || !(1..=60_000).contains(&ttl_ms) {
            return error_body(&ProtocolError::new(
                ErrorCode::JsonRpc(JsonRpcErrorCode::InvalidParams),
                "Invalid intent bounds",
            ));
        }
        self.claims.prune_expired(now_ms);
        self.claim_expiries
            .retain(|claim| !claim.is_expired(now_ms));
        let mut targets = anchors.to_vec();
        targets.sort();
        targets.dedup();
        let renewal = self.claim_expiries.iter().position(|claim| {
            claim.client_id == *client
                && claim.workspace_id == workspace
                && claim.target_blocks == targets
        });
        if renewal.is_none() {
            if self.claim_expiries.len() >= MAX_LIVE_INTENTS {
                return error_body(&ProtocolError::new(
                    INTENT_CAPACITY_ERROR_CODE,
                    "Intent capacity reached",
                ));
            }
            if self
                .claim_expiries
                .iter()
                .filter(|claim| claim.client_id == *client)
                .count()
                >= MAX_CLIENT_INTENTS
            {
                return error_body(&ProtocolError::new(
                    INTENT_CAPACITY_ERROR_CODE,
                    "Client intent capacity reached",
                ));
            }
        }
        let status = match self
            .claims
            .claim(client.clone(), workspace, &targets, ttl_ms, now_ms)
        {
            ClaimResult::Acquired(claim) => {
                if let Some(index) = renewal {
                    let old = self.claim_expiries.swap_remove(index);
                    self.claims.release(&old.claim_id);
                }
                self.claim_expiries.push(claim);
                "acquired"
            }
            ClaimResult::Contended(_) => "contended",
        };
        let progress_emitted = self.arbitrator.throttler_mut().should_emit(
            client,
            now_ms,
            INTENT_PROGRESS_THROTTLE_MS,
        );
        format!("{{\"status\":\"{status}\",\"progress_emitted\":{progress_emitted}}}")
    }

    /// Remembers that an agent commit reached `revision_after` naming `blocks`.
    pub(crate) fn record_commit(&mut self, revision_after: u64, blocks: Vec<String>) {
        if self.writes.len() == MAX_WRITE_LOG {
            if let Some((revision, _)) = self.writes.pop_front() {
                self.history_floor = revision;
            }
        }
        self.writes.push_back((revision_after, blocks));
        if let Some((_, revision)) = &mut self.observed {
            *revision = revision_after;
        }
        // A committed edit supersedes advisory intents, including overlapping
        // intents announced by another agent. They never prevent this commit.
        self.claims = SoftClaimManager::new();
        self.claim_expiries.clear();
    }

    /// Sorted, deduplicated anchor IDs touched by remembered commits after `expected`.
    ///
    /// Upper work bound: `MAX_WRITE_LOG` (256) remembered commits times at most 512
    /// anchor IDs per transaction (`MAX_OPS_PER_TRANSACTION` = 256 operations, at most
    /// 2 anchors each), or at most 131,072 examined anchor IDs before `BTreeSet`
    /// deduplication.
    fn modified_since(&self, expected: BufferRevision) -> Vec<String> {
        let changed: BTreeSet<&str> = self
            .writes
            .iter()
            .filter(|(revision_after, _)| *revision_after > expected.get())
            .flat_map(|(_, blocks)| blocks.iter().map(String::as_str))
            .collect();
        changed.into_iter().map(str::to_owned).collect()
    }

    /// The JSON-RPC error body for a request the arbitrator refuses, else `None`.
    ///
    /// `workspace` is passed as both the requested and the active workspace:
    /// workspace identity stays the reducer's check, so a mismatch is still
    /// answered there.
    pub(crate) fn refusal(
        &mut self,
        client: &ClientId,
        workspace: &str,
        expected: BufferRevision,
        current: BufferRevision,
        transaction: &Transaction,
    ) -> Option<String> {
        if expected.get() < self.history_floor {
            return None;
        }
        let targets: Vec<String> = transaction_anchor_ids(transaction)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let modified = self.modified_since(expected);
        let now_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let error = self
            .arbitrator
            .arbitrate_transaction(
                client, workspace, expected, &targets, current, workspace, &modified, false, now_ms,
            )
            .err()?;
        Some(error_body(&error))
    }
}

fn error_body(error: &ProtocolError) -> String {
    let message = JsonValue::String(error.message.clone()).serialize();
    let data = error.data.as_ref().map_or_else(String::new, |data| {
        format!(",\"data\":{}", data.serialize())
    });
    format!(
        "{{\"error\":{{\"code\":{},\"message\":{message}{data}}}}}",
        error.code.code()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: F-025-STA-01 - intent progress uses the shared per-client 50 ms throttle.
    #[test]
    fn intent_progress_is_bounded_per_client_from_zero_time() {
        let mut gate = CollisionGate::new();
        let flooding = ClientId("flooding".into());
        let other = ClientId("other".into());
        let anchor = vec!["anchor".into()];

        assert_eq!(
            gate.claim(&flooding, "ws", &anchor, 60_000, 0),
            "{\"status\":\"acquired\",\"progress_emitted\":true}"
        );
        for now_ms in 1..50 {
            assert_eq!(
                gate.claim(&flooding, "ws", &anchor, 60_000, now_ms),
                "{\"status\":\"acquired\",\"progress_emitted\":false}"
            );
        }
        assert_eq!(
            gate.claim(&other, "ws", &anchor, 60_000, 1),
            "{\"status\":\"contended\",\"progress_emitted\":true}"
        );
        assert_eq!(
            gate.claim(&other, "ws", &anchor, 60_000, 2),
            "{\"status\":\"contended\",\"progress_emitted\":false}"
        );
        assert_eq!(
            gate.claim(&flooding, "ws", &anchor, 60_000, 50),
            "{\"status\":\"acquired\",\"progress_emitted\":true}"
        );
    }

    // traceability: F-025-EVT-01 - session intents contend, expire exactly at TTL and release bounded capacity.
    #[test]
    fn session_intents_contend_expire_and_release_capacity() {
        let mut gate = CollisionGate::new();
        let a = ClientId("a".into());
        let b = ClientId("b".into());
        let anchor = vec!["a".into()];
        for (count, ttl) in [(0, 1), (1, 0), (257, 1), (1, 60_001)] {
            assert!(gate
                .claim(&a, "ws", &vec!["a".into(); count], ttl, 0)
                .contains("Invalid intent"));
        }
        let mut boundary = CollisionGate::new();
        assert!(boundary
            .claim(&a, "ws", &vec!["a".into(); 256], 1, 0)
            .contains("acquired"));
        assert!(gate.claim(&a, "ws", &anchor, 10, 0).contains("acquired"));
        assert!(gate.claim(&b, "ws", &anchor, 10, 9).contains("contended"));
        assert!(gate.claim(&b, "ws", &anchor, 10, 10).contains("acquired"));
        // Re-announcing the same intent renews one live claim.
        for _ in 0..256 {
            assert!(gate.claim(&b, "ws", &anchor, 10, 10).contains("acquired"));
        }
        assert_eq!(gate.claim_expiries.len(), 1);
        assert!(gate.claim(&a, "ws", &anchor, 10, 15).contains("contended"));
        assert!(gate
            .claim(&a, "ws", &["other".into()], 10, 10)
            .contains("acquired"));
        // One client cannot consume the session capacity, even with distinct sets.
        for index in 1..16 {
            assert!(gate
                .claim(&b, "ws", &[format!("b{index}")], 10, 10)
                .contains("acquired"));
        }
        assert!(gate
            .claim(&b, "ws", &["b16".into()], 10, 10)
            .contains("Client intent capacity"));
        assert!(gate.claim(&b, "ws", &anchor, 10, 10).contains("acquired"));
        // Distinct clients fill N-1, N, N+1 session slots.
        for index in gate.claim_expiries.len()..MAX_LIVE_INTENTS - 1 {
            assert!(gate
                .claim(
                    &ClientId(format!("c{index}")),
                    "ws",
                    &[format!("c{index}")],
                    10,
                    10
                )
                .contains("acquired"));
        }
        assert_eq!(gate.claim_expiries.len(), MAX_LIVE_INTENTS - 1);
        assert!(gate
            .claim(&a, "ws", &["last".into()], 10, 10)
            .contains("acquired"));
        assert_eq!(gate.claim_expiries.len(), MAX_LIVE_INTENTS);
        assert!(gate.claim(&b, "ws", &anchor, 10, 10).contains("acquired"));
        assert!(gate
            .claim(
                &ClientId("overflow".into()),
                "ws",
                &["overflow".into()],
                10,
                10
            )
            .contains("Intent capacity"));
        assert!(gate.claim(&a, "ws", &anchor, 10, 20).contains("acquired"));
        assert_eq!(gate.claim_expiries.len(), 1);
        assert_distinct_expiry_renewal_contends_until_new_ttl();
    }

    // P3-417-RENEW-01/02/03, R921-417-ORACLE-01:
    // Dedicated discriminating renewal fixture with distinct initial and renewed expiries.
    // Initial claim at t=1 with TTL 10 ms expires at t=11 (before t=15); renewal at t=10 with
    // TTL 10 ms extends expiry to t=20. A mutant that releases the newly acquired claim instead
    // of the old claim leaves only the t=1..11 claim in SoftClaimManager, failing at t=15.
    fn assert_distinct_expiry_renewal_contends_until_new_ttl() {
        let mut gate = CollisionGate::new();
        let a = ClientId("a".into());
        let b = ClientId("b".into());
        let anchor = vec!["a".into()];

        assert_eq!(
            gate.claim(&a, "ws", &[], 10, 0),
            "{\"error\":{\"code\":-32602,\"message\":\"Invalid intent bounds\"}}"
        );

        // Seed B at t=1 with TTL 10 ms (initial expiry t=11 < 15).
        assert_eq!(
            gate.claim(&b, "ws", &anchor, 10, 1),
            "{\"status\":\"acquired\",\"progress_emitted\":true}"
        );
        // Repeatedly renew B at t=10 with TTL 10 ms (renewed expiry t=20).
        for _ in 0..256 {
            assert_eq!(
                gate.claim(&b, "ws", &anchor, 10, 10),
                "{\"status\":\"acquired\",\"progress_emitted\":false}"
            );
        }
        assert_eq!(gate.claim_expiries.len(), 1);

        // At t=15 (past the initial t=11 expiry, before the renewed t=20 expiry),
        // client A must still observe contention.
        assert_eq!(
            gate.claim(&a, "ws", &anchor, 10, 15),
            "{\"status\":\"contended\",\"progress_emitted\":true}"
        );
        assert_eq!(gate.claim_expiries.len(), 1);

        // At exact renewed expiry t=20, client A acquires the anchor.
        assert_eq!(
            gate.claim(&a, "ws", &anchor, 10, 20),
            "{\"status\":\"acquired\",\"progress_emitted\":false}"
        );
        assert_eq!(gate.claim_expiries.len(), 1);

        // Exact wire codes and messages for per-ClientId (16) and global (256) caps.
        for index in 1..MAX_CLIENT_INTENTS {
            assert_eq!(
                gate.claim(&a, "ws", &[format!("a{index}")], 10, 20),
                "{\"status\":\"acquired\",\"progress_emitted\":false}"
            );
        }
        assert_eq!(
            gate.claim(&a, "ws", &["a-overflow".into()], 10, 20),
            "{\"error\":{\"code\":-32000,\"message\":\"Client intent capacity reached\"}}"
        );
        for index in gate.claim_expiries.len()..MAX_LIVE_INTENTS {
            assert_eq!(
                gate.claim(
                    &ClientId(format!("c{index}")),
                    "ws",
                    &[format!("c{index}")],
                    10,
                    20
                ),
                "{\"status\":\"acquired\",\"progress_emitted\":true}"
            );
        }
        assert_eq!(
            gate.claim(
                &ClientId("overflow".into()),
                "ws",
                &["overflow".into()],
                10,
                20
            ),
            "{\"error\":{\"code\":-32000,\"message\":\"Intent capacity reached\"}}"
        );
    }

    // traceability: F-025-UNW-01 - human edits and document replacement clear intents/history; commits never wait for claims.
    #[test]
    fn intent_state_resets_on_human_revision_or_document_change() {
        let mut gate = CollisionGate::new();
        let a = ClientId("a".into());
        let b = ClientId("b".into());
        let anchor = vec!["a".into()];
        let key = editxr_core::state::DocumentKey {
            editor_instance_id: 1,
            open_generation: 1,
        };
        gate.reconcile(Some(key), Some("ws"), 0);
        assert!(gate
            .claim(&a, "ws", &anchor, 60_000, 0)
            .contains("acquired"));
        gate.reconcile(Some(key), Some("ws"), 0);
        assert!(gate
            .claim(&b, "ws", &anchor, 60_000, 1)
            .contains("contended"));
        gate.reconcile(Some(key), Some("ws"), 1); // a human edit has advanced revision
        assert!(gate
            .claim(&b, "ws", &anchor, 60_000, 1)
            .contains("acquired"));
        gate.record_commit(2, anchor.clone());
        gate.reconcile(Some(key), Some("ws"), 2);
        assert_eq!(gate.modified_since(BufferRevision::INITIAL), anchor);
        assert!(gate
            .claim(&a, "ws", &anchor, 60_000, 2)
            .contains("acquired"));
        gate.reconcile(
            Some(editxr_core::state::DocumentKey {
                open_generation: 2,
                ..key
            }),
            Some("ws"),
            2,
        );
        assert!(gate.modified_since(BufferRevision::INITIAL).is_empty());
        assert!(gate
            .claim(&b, "ws", &anchor, 60_000, 2)
            .contains("acquired"));
        gate.reconcile(
            Some(editxr_core::state::DocumentKey {
                open_generation: 2,
                ..key
            }),
            Some("new-workspace"),
            2,
        );
        assert!(gate
            .claim(&a, "ws", &anchor, 60_000, 2)
            .contains("acquired"));
    }

    // traceability: F-025-EVT-02 - the write log keeps exactly MAX_WRITE_LOG commits and evicts the oldest.
    #[test]
    fn write_log_holds_exactly_the_cap_and_evicts_the_oldest() {
        use editxr_document::{
            Affinity, AnchorId, AnchorRef, MutationOrigin, TransactionId, TransactionMetadata,
        };

        let mut gate = CollisionGate::new();
        for revision in 1..MAX_WRITE_LOG as u64 {
            gate.record_commit(revision, vec![format!("b{revision}")]);
        }
        assert_eq!(
            gate.modified_since(BufferRevision::INITIAL).len(),
            MAX_WRITE_LOG - 1
        );
        gate.record_commit(MAX_WRITE_LOG as u64, vec![format!("b{MAX_WRITE_LOG}")]);
        let at_cap = gate.modified_since(BufferRevision::INITIAL);
        assert_eq!(at_cap.len(), MAX_WRITE_LOG);
        assert!(at_cap.contains(&"b1".to_owned()));

        let over = (MAX_WRITE_LOG + 1) as u64;
        gate.record_commit(over, vec![format!("b{over}")]);
        let past_cap = gate.modified_since(BufferRevision::INITIAL);
        assert_eq!(past_cap.len(), MAX_WRITE_LOG);
        assert!(!past_cap.contains(&"b1".to_owned()));
        assert!(past_cap.contains(&"b2".to_owned()));
        assert!(past_cap.contains(&format!("b{over}")));
        let client = ClientId("stale".into());
        let transaction = |ids: &[&str]| Transaction {
            id: TransactionId("stale".into()),
            origin: MutationOrigin::Agent {
                client_id: client.clone(),
            },
            base_revision: BufferRevision::INITIAL,
            ops: ids
                .iter()
                .map(|id| EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id: AnchorId((*id).into()),
                        affinity: Affinity::After,
                    },
                    text: "x".into(),
                })
                .collect(),
            metadata: TransactionMetadata::default(),
        };
        let rev = BufferRevision::from_u64(over);
        // Below the eviction floor, even a known intersection must not look complete.
        assert!(gate
            .refusal(
                &client,
                "ws",
                BufferRevision::INITIAL,
                rev,
                &transaction(&["b1", "b5"])
            )
            .is_none());
        assert!(gate
            .refusal(
                &client,
                "ws",
                BufferRevision::from_u64(1),
                rev,
                &transaction(&["b5"])
            )
            .unwrap()
            .contains("conflicting_blocks"));
        let mut reset = CollisionGate::new();
        reset.reconcile(None, Some("ws"), 0);
        reset.record_commit(1, vec!["x".into()]);
        reset.reconcile(None, Some("ws"), 2); // unrecorded human revision
        reset.record_commit(3, vec!["y".into()]);
        let current = BufferRevision::from_u64(3);
        assert!(reset
            .refusal(
                &client,
                "ws",
                BufferRevision::INITIAL,
                current,
                &transaction(&["x", "y"])
            )
            .is_none());
        assert!(reset
            .refusal(
                &client,
                "ws",
                BufferRevision::from_u64(2),
                current,
                &transaction(&["y"])
            )
            .unwrap()
            .contains("conflicting_blocks"));
    }
}
