//! Global Stop Agents (spec §19K.2, F-027).
//!
//! Provides an emergency stop mechanism that halts agent mutations, requests cancellation
//! where supported, preserves already committed transactions without rollback, preserves
//! pending proposals, and supports explicit resumption.

use std::collections::HashMap;

use editxr_document::ClientId;

use crate::protocol::{ApplicationErrorCode, ErrorCode, ProtocolError};

/// Cancellation capability and status of a registered agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCancellationHandle {
    /// Client identifier of the agent.
    pub client_id: ClientId,
    /// Whether the agent transport/adapter supports out-of-band cancellation.
    pub supports_cancellation: bool,
    /// Whether a cancellation request was dispatched to this agent.
    pub cancellation_requested: bool,
}

/// Summary returned when agents are stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopSummary {
    /// Agents that received a cancellation signal.
    pub cancelled_agents: Vec<ClientId>,
    /// Agents that do not support cancellation (mutations are still denied fail-closed).
    pub unsupported_agents: Vec<ClientId>,
    /// Timestamp when stop took effect.
    pub stopped_at_ms: u64,
}

/// Global stop controller governing agent mutation permissions (spec §19K.2).
#[derive(Debug, Default)]
pub struct GlobalStopController {
    is_stopped: bool,
    stopped_at_ms: Option<u64>,
    stopped_by: Option<String>,
    agents: HashMap<ClientId, AgentCancellationHandle>,
}

impl GlobalStopController {
    /// Creates a new global stop controller in running state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            is_stopped: false,
            stopped_at_ms: None,
            stopped_by: None,
            agents: HashMap::new(),
        }
    }

    /// Registers an agent and its cancellation capability.
    /// Registrations during an active stop inherit its cancellation request where supported.
    pub fn register_agent(&mut self, client_id: ClientId, supports_cancellation: bool) {
        let cancellation_requested = self.is_stopped && supports_cancellation;
        self.agents.insert(
            client_id.clone(),
            AgentCancellationHandle {
                client_id,
                supports_cancellation,
                cancellation_requested,
            },
        );
    }

    /// Unregisters an agent upon disconnect.
    pub fn unregister_agent(&mut self, client_id: &ClientId) -> bool {
        self.agents.remove(client_id).is_some()
    }

    /// Returns true if the global stop state is currently active (F-027-STA-01).
    #[must_use]
    pub const fn is_stopped(&self) -> bool {
        self.is_stopped
    }

    /// Triggers the emergency stop on all agents (spec §19K.2, F-027-EVT-01).
    ///
    /// - Denies all future agent mutations immediately (code 1010).
    /// - Requests cancellation where supported.
    /// - For agents lacking cancellation support, fails closed by blocking mutations.
    pub fn stop_agents(&mut self, stopped_by: &str, now_ms: u64) -> StopSummary {
        self.is_stopped = true;
        self.stopped_at_ms = Some(now_ms);
        self.stopped_by = Some(stopped_by.to_string());

        let mut cancelled_agents = Vec::new();
        let mut unsupported_agents = Vec::new();

        for handle in self.agents.values_mut() {
            if handle.supports_cancellation {
                handle.cancellation_requested = true;
                cancelled_agents.push(handle.client_id.clone());
            } else {
                unsupported_agents.push(handle.client_id.clone());
            }
        }

        StopSummary {
            cancelled_agents,
            unsupported_agents,
            stopped_at_ms: now_ms,
        }
    }

    /// Resumes agent access explicitly (scenario "Restart agent access explicitly").
    pub fn resume_agents(&mut self) -> bool {
        if self.is_stopped {
            self.is_stopped = false;
            self.stopped_at_ms = None;
            self.stopped_by = None;
            for handle in self.agents.values_mut() {
                handle.cancellation_requested = false;
            }
            true
        } else {
            false
        }
    }

    /// Verifies whether an incoming mutation is permitted under the stop state (F-027-STA-01).
    ///
    /// Human edits are NEVER blocked by Global Stop Agents.
    /// Agent mutations return `AgentMutationsStopped` (code 1010) while stopped.
    ///
    /// # Errors
    /// Returns `ProtocolError` with code 1010 if an agent attempts a mutation while stopped.
    pub fn verify_mutation_allowed(
        &self,
        client_id: &ClientId,
        is_human: bool,
    ) -> Result<(), ProtocolError> {
        if is_human {
            return Ok(());
        }

        if self.is_stopped {
            return Err(ProtocolError::new(
                ErrorCode::Application(ApplicationErrorCode::AgentMutationsStopped),
                format!(
                    "Agent mutations stopped by user; request from client '{}' denied (code 1010)",
                    client_id.0
                ),
            ));
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "stop_late_registration_tests.rs"]
mod stop_late_registration_tests;
