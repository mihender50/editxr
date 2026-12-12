//! Multi-Agent Collision Management (spec §19I, F-025).
//!
//! Provides soft intent claiming, stale transaction arbitration, human priority
//! enforcement, focus-stealing prevention, and high-volume progress throttling.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use editxr_document::{BufferRevision, ClientId};

use crate::json::JsonValue;
use crate::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};

/// Unique identifier for an intent claim.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClaimId(pub String);

impl ClaimId {
    /// Generates a new unique claim identifier.
    #[must_use]
    pub fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        Self(format!("claim-{id}"))
    }
}

impl Default for ClaimId {
    fn default() -> Self {
        Self::new()
    }
}

/// A soft intent claim on one or more document blocks (spec §19I.1, F-025-EVT-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentClaim {
    /// Unique claim identifier.
    pub claim_id: ClaimId,
    /// Client that acquired the claim.
    pub client_id: ClientId,
    /// Workspace identifier where the claim applies.
    pub workspace_id: String,
    /// Stable block identifiers claimed.
    pub target_blocks: Vec<String>,
    /// Logical timestamp (in milliseconds) when the claim was acquired.
    pub acquired_at_ms: u64,
    /// Time-to-live in milliseconds.
    pub ttl_ms: u64,
}

impl IntentClaim {
    /// Returns true if the claim has expired past `now_ms` (F-025-STA-01).
    #[must_use]
    pub const fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.acquired_at_ms.saturating_add(self.ttl_ms)
    }

    /// Returns the remaining TTL in milliseconds, or 0 if expired.
    #[must_use]
    pub const fn ttl_remaining(&self, now_ms: u64) -> u64 {
        let expiry = self.acquired_at_ms.saturating_add(self.ttl_ms);
        expiry.saturating_sub(now_ms)
    }
}

/// Information about a contention on a claimed block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimContention {
    /// Client holding the existing claim.
    pub existing_owner: ClientId,
    /// Block identifiers under contention.
    pub contended_blocks: Vec<String>,
    /// Remaining TTL in milliseconds of the existing claim.
    pub ttl_remaining_ms: u64,
}

/// Result of attempting to acquire a soft intent claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimResult {
    /// Claim acquired successfully.
    Acquired(IntentClaim),
    /// Claim contended by another active agent.
    Contended(ClaimContention),
}

/// Soft claim manager coordinating intent reservations across agents (spec §19I.1).
#[derive(Debug, Default)]
pub struct SoftClaimManager {
    claims: HashMap<ClaimId, IntentClaim>,
}

impl SoftClaimManager {
    /// Creates a new empty soft claim manager.
    #[must_use]
    pub fn new() -> Self {
        Self {
            claims: HashMap::new(),
        }
    }

    /// Attempts to register an intent claim (F-025-EVT-01).
    ///
    /// If any block in `target_blocks` is already claimed by a DIFFERENT agent
    /// whose claim has not yet expired, returns `ClaimResult::Contended`.
    /// Otherwise registers and returns the new claim.
    pub fn claim(
        &mut self,
        client_id: ClientId,
        workspace_id: &str,
        target_blocks: &[String],
        ttl_ms: u64,
        now_ms: u64,
    ) -> ClaimResult {
        // Prune expired claims first (F-025-STA-01, F-025-UNW-01)
        self.prune_expired(now_ms);

        let targets: HashSet<&str> = target_blocks.iter().map(String::as_str).collect();

        // Check for contention
        for existing in self.claims.values() {
            if existing.workspace_id == workspace_id
                && existing.client_id != client_id
                && !existing.is_expired(now_ms)
            {
                let overlaps: Vec<String> = existing
                    .target_blocks
                    .iter()
                    .filter(|b| targets.contains(b.as_str()))
                    .cloned()
                    .collect();

                if !overlaps.is_empty() {
                    return ClaimResult::Contended(ClaimContention {
                        existing_owner: existing.client_id.clone(),
                        contended_blocks: overlaps,
                        ttl_remaining_ms: existing.ttl_remaining(now_ms),
                    });
                }
            }
        }

        // Acquire new claim
        let claim = IntentClaim {
            claim_id: ClaimId::new(),
            client_id,
            workspace_id: workspace_id.to_string(),
            target_blocks: target_blocks.to_vec(),
            acquired_at_ms: now_ms,
            ttl_ms,
        };

        self.claims.insert(claim.claim_id.clone(), claim.clone());
        ClaimResult::Acquired(claim)
    }

    /// Releases a claim explicitly.
    pub fn release(&mut self, claim_id: &ClaimId) -> bool {
        self.claims.remove(claim_id).is_some()
    }

    /// Removes all expired claims automatically (spec §19I.1, F-025-STA-01, F-025-UNW-01).
    pub fn prune_expired(&mut self, now_ms: u64) -> usize {
        let before = self.claims.len();
        self.claims.retain(|_, c| !c.is_expired(now_ms));
        before.saturating_sub(self.claims.len())
    }

    /// Records human edit on one or more blocks (F-025 scenario "Human edits claimed block").
    ///
    /// Human edits NEVER wait on or block for agent soft claims.
    /// Any overlapping agent soft claims are immediately evicted and returned
    /// so the agent may be notified.
    pub fn human_edit(
        &mut self,
        workspace_id: &str,
        modified_blocks: &[String],
    ) -> Vec<IntentClaim> {
        let mod_set: HashSet<&str> = modified_blocks.iter().map(String::as_str).collect();
        let mut evicted = Vec::new();

        self.claims.retain(|_, claim| {
            if claim.workspace_id == workspace_id {
                let overlaps = claim
                    .target_blocks
                    .iter()
                    .any(|b| mod_set.contains(b.as_str()));
                if overlaps {
                    evicted.push(claim.clone());
                    return false;
                }
            }
            true
        });

        evicted
    }

    /// Returns active claims for a given client.
    #[must_use]
    pub fn claims_for_client(&self, client_id: &ClientId, now_ms: u64) -> Vec<IntentClaim> {
        self.claims
            .values()
            .filter(|c| c.client_id == *client_id && !c.is_expired(now_ms))
            .cloned()
            .collect()
    }

    /// Checks if a block is currently claimed by another agent.
    #[must_use]
    pub fn is_claimed_by_other(
        &self,
        workspace_id: &str,
        block_id: &str,
        client_id: &ClientId,
        now_ms: u64,
    ) -> Option<ClientId> {
        for claim in self.claims.values() {
            if claim.workspace_id == workspace_id
                && claim.client_id != *client_id
                && !claim.is_expired(now_ms)
                && claim.target_blocks.iter().any(|b| b == block_id)
            {
                return Some(claim.client_id.clone());
            }
        }
        None
    }
}

/// Detailed collision metadata returned on revision or block conflict (spec §19I.2, F-025-EVT-02).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollisionMetadata {
    /// Expected base revision provided in request.
    pub base_revision: BufferRevision,
    /// Actual current revision of the buffer.
    pub current_revision: BufferRevision,
    /// Block IDs that collided with concurrent modifications.
    pub conflicting_blocks: Vec<String>,
    /// Actionable diagnostic explanation.
    pub details: String,
}

/// Maximum cached active or recently active clients; overflow evicts the least recently seen.
const MAX_TRACKED_PROGRESS_CLIENTS: usize = 256;

#[derive(Debug)]
struct ClientProgress {
    last_progress_ms: u64,
    last_seen_ms: u64,
    last_seen_order: u64,
    coalesced_count: usize,
}

/// Throttles high-volume agent progress emissions to protect UI responsiveness (spec §19I.4).
#[derive(Debug, Default)]
pub struct ProgressThrottler {
    clients: HashMap<ClientId, ClientProgress>,
    next_seen_order: u64,
}

impl ProgressThrottler {
    /// Creates a new progress throttler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decides whether a progress report should be emitted or throttled/coalesced.
    ///
    /// Returns `true` if this report should be immediately dispatched to the UI,
    /// or `false` if it was throttled (coalesced) to avoid event flooding.
    pub fn should_emit(
        &mut self,
        client_id: &ClientId,
        now_ms: u64,
        throttle_interval_ms: u64,
    ) -> bool {
        self.clients
            .retain(|_, state| now_ms.saturating_sub(state.last_seen_ms) < throttle_interval_ms);

        let seen_order = self.next_seen_order;
        self.next_seen_order = self.next_seen_order.saturating_add(1);
        if let Some(state) = self.clients.get_mut(client_id) {
            state.last_seen_ms = now_ms;
            state.last_seen_order = seen_order;
            if now_ms.saturating_sub(state.last_progress_ms) >= throttle_interval_ms {
                state.last_progress_ms = now_ms;
                state.coalesced_count = 0;
                true
            } else {
                state.coalesced_count += 1;
                false
            }
        } else {
            if self.clients.len() >= MAX_TRACKED_PROGRESS_CLIENTS {
                if let Some(oldest) = self
                    .clients
                    .iter()
                    .min_by_key(|(_, state)| state.last_seen_order)
                    .map(|(client, _)| client.clone())
                {
                    self.clients.remove(&oldest);
                }
            }
            self.clients.insert(
                client_id.clone(),
                ClientProgress {
                    last_progress_ms: now_ms,
                    last_seen_ms: now_ms,
                    last_seen_order: seen_order,
                    coalesced_count: 0,
                },
            );
            true
        }
    }

    /// Returns the number of coalesced progress reports for a client since last emission.
    #[must_use]
    pub fn coalesced_count(&self, client_id: &ClientId) -> usize {
        self.clients
            .get(client_id)
            .map_or(0, |state| state.coalesced_count)
    }
}

#[cfg(test)]
mod progress_throttler_tests {
    use super::ProgressThrottler;
    use editxr_document::ClientId;

    // traceability: F-025-STA-01 - historical client churn cannot grow throttle state without bound.
    #[test]
    fn progress_throttler_bounds_historical_client_state() {
        let mut throttler = ProgressThrottler::new();
        let oldest = ClientId("client-0".into());
        assert!(throttler.should_emit(&oldest, 0, 50));

        for index in 1..256 {
            assert!(throttler.should_emit(&ClientId(format!("client-{index}")), 0, 50));
        }

        // Keep this recently active client inside its existing window while new clients churn.
        assert!(!throttler.should_emit(&oldest, 1, 50));
        assert!(throttler.should_emit(&ClientId("client-new".into()), 1, 50));
        assert!(!throttler.should_emit(&oldest, 2, 50));

        // Once evicted under sustained churn, a returning client gets a fresh window.
        for index in 0..256 {
            assert!(throttler.should_emit(&ClientId(format!("churn-{index}")), 2, 50));
        }
        assert!(throttler.should_emit(&oldest, 3, 50));
    }
}

/// Priority tier for transaction requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RequestPriority {
    /// Background agent transaction.
    Agent = 0,
    /// Human interactive keystroke or command (highest priority).
    Human = 1,
}

/// An entry in the deterministic request arbitration queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRequest {
    /// Sequence ticket assigned on arrival.
    pub sequence_number: u64,
    /// Originating client.
    pub client_id: ClientId,
    /// Target workspace.
    pub workspace_id: String,
    /// Priority tier.
    pub priority: RequestPriority,
    /// Description of the request payload.
    pub payload_summary: String,
}

/// Multi-Agent Collision and Arbitration Manager (spec §19I, F-025).
#[derive(Debug)]
pub struct CollisionArbitrator {
    claims: SoftClaimManager,
    throttler: ProgressThrottler,
    dirty_conflict_active: bool,
    focus_held_by_human: bool,
    next_sequence: u64,
    pending_queue: VecDeque<QueuedRequest>,
}

impl Default for CollisionArbitrator {
    fn default() -> Self {
        Self::new()
    }
}

impl CollisionArbitrator {
    /// Creates a new collision arbitrator with clean state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            claims: SoftClaimManager::new(),
            throttler: ProgressThrottler::new(),
            dirty_conflict_active: false,
            focus_held_by_human: true, // Default to human having UI focus
            next_sequence: 1,
            pending_queue: VecDeque::new(),
        }
    }

    /// Accesses the soft claim manager.
    pub fn claims_mut(&mut self) -> &mut SoftClaimManager {
        &mut self.claims
    }

    /// Immutable access to the soft claim manager.
    #[must_use]
    pub const fn claims(&self) -> &SoftClaimManager {
        &self.claims
    }

    /// Accesses the progress throttler.
    pub fn throttler_mut(&mut self) -> &mut ProgressThrottler {
        &mut self.throttler
    }

    /// Sets whether an external dirty file conflict modal is active.
    pub fn set_dirty_conflict(&mut self, active: bool) {
        self.dirty_conflict_active = active;
    }

    /// Returns true if a dirty conflict modal is currently active.
    #[must_use]
    pub const fn is_dirty_conflict_active(&self) -> bool {
        self.dirty_conflict_active
    }

    /// Sets whether the human user currently holds active UI focus.
    pub fn set_human_focus(&mut self, held: bool) {
        self.focus_held_by_human = held;
    }

    /// Checks whether an agent or background system is permitted to steal UI focus.
    ///
    /// Invariant: Background systems CANNOT steal focus while human has focus (F-025 scenario).
    #[must_use]
    pub const fn can_steal_focus(&self, is_human: bool) -> bool {
        if is_human {
            true
        } else {
            !self.focus_held_by_human
        }
    }

    /// Enqueues a request into the deterministic request queue.
    ///
    /// Human requests are placed ahead of background agent requests (priority ordering),
    /// while preserving FIFO order within the same priority tier.
    pub fn enqueue_request(
        &mut self,
        client_id: ClientId,
        workspace_id: &str,
        priority: RequestPriority,
        payload_summary: &str,
    ) -> u64 {
        let seq = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);

        let req = QueuedRequest {
            sequence_number: seq,
            client_id,
            workspace_id: workspace_id.to_string(),
            priority,
            payload_summary: payload_summary.to_string(),
        };

        if priority == RequestPriority::Human {
            // Find insertion point before first non-human request
            let idx = self
                .pending_queue
                .iter()
                .position(|r| r.priority < RequestPriority::Human)
                .unwrap_or(self.pending_queue.len());
            self.pending_queue.insert(idx, req);
        } else {
            self.pending_queue.push_back(req);
        }

        seq
    }

    /// Pops the next request to be processed from the queue.
    pub fn pop_next_request(&mut self) -> Option<QueuedRequest> {
        self.pending_queue.pop_front()
    }

    /// Returns the number of pending requests in the queue.
    #[must_use]
    pub fn pending_request_count(&self) -> usize {
        self.pending_queue.len()
    }

    /// Arbitrates a mutation transaction before single-writer execution (spec §19I.2).
    ///
    /// Validates:
    /// 1. Dirty conflict modal precedence (F-025 scenario "Dirty conflict outranks agent transaction").
    /// 2. Workspace boundary matching (F-025 scenario "Two agents and one human use three copies...").
    /// 3. Revision fence and target intersection (F-025-EVT-02, scenario "Conflict reports changed IDs").
    /// 4. Soft claim contention against other agents.
    ///
    /// # Errors
    /// Returns `ProtocolError` with appropriate `ApplicationErrorCode` on collision or conflict.
    #[allow(clippy::too_many_arguments)]
    pub fn arbitrate_transaction(
        &mut self,
        client_id: &ClientId,
        workspace_id: &str,
        expected_rev: BufferRevision,
        target_blocks: &[String],
        current_rev: BufferRevision,
        active_workspace: &str,
        modified_since_expected: &[String],
        is_human: bool,
        now_ms: u64,
    ) -> Result<(), ProtocolError> {
        // Human edits outrank all agent locks and conflicts (Human priority)
        if is_human {
            self.claims.human_edit(workspace_id, target_blocks);
            return Ok(());
        }

        // 1. Dirty external file conflict takes absolute precedence over agent mutations
        if self.dirty_conflict_active {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::ConflictModalActive),
                "External file has unsaved conflicting modifications; agent mutation rejected",
            ));
        }

        // 2. Strict workspace isolation
        if workspace_id != active_workspace {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::WorkspaceMismatch),
                format!(
                    "Workspace mismatch: requested {workspace_id} != active {active_workspace}"
                ),
            ));
        }

        // 3. Stale revision fence check
        if expected_rev != current_rev {
            let target_set: HashSet<&str> = target_blocks.iter().map(String::as_str).collect();
            let collisions: Vec<String> = modified_since_expected
                .iter()
                .filter(|b| target_set.contains(b.as_str()))
                .cloned()
                .collect();

            if !collisions.is_empty() {
                // The changed, intersecting IDs let the agent re-read precisely
                // instead of retrying the whole document (spec §19I.3).
                let data = JsonValue::Object(vec![
                    (
                        "expected_revision".to_string(),
                        JsonValue::Number(expected_rev.get() as f64),
                    ),
                    (
                        "actual_revision".to_string(),
                        JsonValue::Number(current_rev.get() as f64),
                    ),
                    (
                        "conflicting_blocks".to_string(),
                        JsonValue::Array(
                            collisions.iter().cloned().map(JsonValue::String).collect(),
                        ),
                    ),
                ]);
                return Err(ProtocolError::new(
                    ErrorCode::Application(ApplicationErrorCode::RevisionConflict),
                    format!(
                        "Revision collision at revision {}: target blocks {:?} were modified since expected revision {}",
                        current_rev, collisions, expected_rev
                    ),
                )
                .with_data(data));
            }
        }

        // 4. Soft claim contention check
        for blk in target_blocks {
            if let Some(other_owner) =
                self.claims
                    .is_claimed_by_other(workspace_id, blk, client_id, now_ms)
            {
                return Err(ProtocolError::new(
                    ErrorCode::Application(ApplicationErrorCode::RevisionConflict),
                    format!(
                        "Target block '{blk}' is currently soft-claimed by another agent ({})",
                        other_owner.0
                    ),
                ));
            }
        }

        Ok(())
    }
}
