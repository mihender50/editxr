//! Bounded source admission in front of the reducer (ADR-003 P3).
//!
//! The terminal runtime must call `offer` before putting a source command on
//! its accepted FIFO. A held command is still owned here and has no reducer
//! sequence number. Worker completions use ADR-013's separate completion lane.

use std::collections::VecDeque;

use crate::command::{AppCommand, InputEvent, RpcRequest};
use crate::effect::Effect;
use crate::state::{DocumentKey, EditorState, ExitPhase};

/// The caller retains a refused command and applies its normal backpressure.
/// The command is boxed by the producer before calling [`IngressGate::offer`],
/// so a full queue does not allocate while constructing a refusal.
#[derive(Debug)]
pub enum OfferError {
    /// The relevant bounded queue is full; caller retains the command.
    Full(Box<AppCommand>),
    /// P1/P2 routing is an unresolved decision; no policy is inferred here.
    ModalPolicyPending(Box<AppCommand>),
    /// A queued quit must reduce before later source can be classified.
    CloseTransitionPending(Box<AppCommand>),
    /// Worker completions belong to the independent completion lane.
    WorkerLaneRequired(Box<AppCommand>),
    /// Arrival ordering cannot be extended without reusing an order number.
    OrderExhausted(Box<AppCommand>),
    /// An open would cross a close transition or unresolved held source.
    OpenTransitionPending(Box<AppCommand>),
}

#[derive(Debug)]
struct QueuedCommand {
    arrival_order: u64,
    command: Box<AppCommand>,
    /// True once source was retained across closed admission, including after
    /// its transfer back to the accepted FIFO.
    held_source: bool,
}

/// Whether an offered command is accepted or held before acceptance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// The command acquired a place in the accepted FIFO.
    Accepted,
    /// The command is retained before acceptance during clean close.
    Held,
}

/// One shared capacity across accepted FIFO and P3 held source commands.
#[derive(Debug)]
pub struct IngressGate {
    accepted: VecDeque<QueuedCommand>,
    held: VecDeque<QueuedCommand>,
    held_for: Option<DocumentKey>,
    /// Replacement stays blocked until every released old-lifetime source
    /// reaches its own reducer outcome, even when `held` is already empty.
    unresolved_held_source: usize,
    queued_close_count: usize,
    next_arrival_order: u64,
    capacity: usize,
}

impl IngressGate {
    /// Default bounded queue size from ADR-013.
    pub const DEFAULT_CAPACITY: usize = 4096;

    /// `capacity` bounds all retained commands in this gate.
    ///
    /// # Panics
    ///
    /// Panics when `capacity` is zero; a zero-capacity gate cannot retain a
    /// command or make progress.
    pub fn with_capacity(capacity: usize) -> Self {
        assert!(capacity > 0, "ingress capacity must be nonzero");
        Self {
            accepted: VecDeque::new(),
            held: VecDeque::new(),
            held_for: None,
            unresolved_held_source: 0,
            queued_close_count: 0,
            next_arrival_order: 0,
            capacity,
        }
    }

    /// Offer a producer-boxed command to the reducer's FIFO, preserving the
    /// same box on refusal. Producers allocate before this admission call;
    /// resource and policy refusals do not clone or allocate the payload.
    ///
    /// # Errors
    ///
    /// Returns the original command when the queue is full, ordering is
    /// exhausted, a close or modal blocks admission, or a worker completion
    /// was sent to the source lane.
    pub fn offer(
        &mut self,
        state: &EditorState,
        command: Box<AppCommand>,
    ) -> Result<Admission, OfferError> {
        if matches!(command.as_ref(), AppCommand::Worker(_)) {
            return Err(OfferError::WorkerLaneRequired(command));
        }
        if matches!(command.as_ref(), AppCommand::OpenInstalled(_))
            && (state.exit_phase != ExitPhase::Editing
                || self.queued_close_count != 0
                || self.unresolved_held_source != 0
                || state.selection_publication.is_some())
        {
            return Err(OfferError::OpenTransitionPending(command));
        }
        if is_source(command.as_ref()) {
            if state.is_conflict_modal_active() || state.is_recovery_modal_active() {
                return Err(OfferError::ModalPolicyPending(command));
            }
            match state.exit_phase {
                ExitPhase::ClosingClean => {
                    if self.accepted.len() + self.held.len() == self.capacity {
                        return Err(OfferError::Full(command));
                    }
                    let Some(order) = self.next_arrival_order.checked_add(1) else {
                        return Err(OfferError::OrderExhausted(command));
                    };
                    if self.held_for.is_none() {
                        self.held_for = state.document_key;
                    }
                    self.next_arrival_order = order;
                    self.unresolved_held_source += 1;
                    self.held.push_back(QueuedCommand {
                        arrival_order: order,
                        command,
                        held_source: true,
                    });
                    return Ok(Admission::Held);
                }
                ExitPhase::DirtyExit(_) => {
                    return Err(OfferError::ModalPolicyPending(command));
                }
                ExitPhase::Editing if self.queued_close_count != 0 || !self.held.is_empty() => {
                    return Err(OfferError::CloseTransitionPending(command));
                }
                ExitPhase::Editing => {}
            }
        }
        if self.accepted.len() + self.held.len() == self.capacity {
            return Err(OfferError::Full(command));
        }
        let Some(order) = self.next_arrival_order.checked_add(1) else {
            return Err(OfferError::OrderExhausted(command));
        };
        self.next_arrival_order = order;
        if matches!(
            command.as_ref(),
            AppCommand::QuitRequested
                | AppCommand::Shutdown(crate::command::ShutdownReason::UserRequest)
        ) {
            self.queued_close_count += 1;
        }
        self.accepted.push_back(QueuedCommand {
            arrival_order: order,
            command,
            held_source: false,
        });
        Ok(Admission::Accepted)
    }

    /// Reduce the FIFO head and close the queued-quit admission gap atomically.
    /// A held source is never returned to the reducer before recovery rearm.
    pub fn reduce_next(&mut self, state: &mut EditorState) -> Option<Vec<Effect>> {
        // The accepted head has moved into the reducer-owned publication
        // flight. Later source and controls stay in FIFO until its completion.
        if state.selection_publication.is_some() {
            return None;
        }
        // A completion can change phase while a source is already retained.
        // Transfer it to the preacceptance hold instead of consuming it in a
        // phase that refuses source. Order is restored during release.
        while state.exit_phase == ExitPhase::ClosingClean
            && self
                .accepted
                .front()
                .is_some_and(|entry| is_source(entry.command.as_ref()))
        {
            let Some(mut entry) = self.accepted.pop_front() else {
                break;
            };
            if self.held_for.is_none() {
                self.held_for = state.document_key;
            }
            if !entry.held_source {
                self.unresolved_held_source += 1;
                entry.held_source = true;
            }
            let position = self
                .held
                .iter()
                .position(|held| held.arrival_order > entry.arrival_order)
                .unwrap_or(self.held.len());
            self.held.insert(position, entry);
        }
        let QueuedCommand {
            command,
            held_source,
            arrival_order,
        } = self.accepted.pop_front()?;
        // A previously accepted open may be queued when a completion or
        // pre-fence abort changes phase. Refuse it visibly before installation;
        // the retained old-lifetime source remains owned by the gate.
        if matches!(command.as_ref(), AppCommand::OpenInstalled(_))
            && (state.exit_phase != ExitPhase::Editing || self.unresolved_held_source != 0)
        {
            state.last_outcome = Some(crate::state::CoreOutcome::Rejected(
                "open refused while close or held source is unresolved".to_owned(),
            ));
            return Some(Vec::new());
        }
        let was_quit = matches!(
            command.as_ref(),
            AppCommand::QuitRequested
                | AppCommand::Shutdown(crate::command::ShutdownReason::UserRequest)
        );
        let effects = crate::reducer::reduce_admitted(state, *command, arrival_order);
        if was_quit {
            self.queued_close_count -= 1;
        }
        if held_source {
            self.unresolved_held_source -= 1;
            if self.unresolved_held_source == 0 {
                self.held_for = None;
            }
        }
        Some(effects)
    }

    /// After a verified pre-fence abort, move held source into FIFO order.
    /// The recovery runtime owns fence reconciliation before calling this.
    ///
    /// # Errors
    ///
    /// Returns an error while close is active, the held document differs
    /// from the installed document, or the accepted FIFO lacks capacity.
    pub fn release_after_cancel(&mut self, state: &EditorState) -> Result<usize, &'static str> {
        if state.exit_phase != ExitPhase::Editing {
            return Err("close has not been canceled and rearmed");
        }
        if self.held.is_empty() {
            return Ok(0);
        }
        if self.held_for != state.document_key {
            return Err("held source belongs to a different document generation");
        }
        if self.accepted.len() + self.held.len() > self.capacity {
            return Err("accepted FIFO lacks room for held source");
        }
        let count = self.held.len();
        // Both queues are internally ordered. Merge by original arrival
        // order so retained controls keep their position relative to held H.
        let mut merged = VecDeque::with_capacity(self.accepted.len() + self.held.len());
        while let (Some(accepted), Some(held)) = (self.accepted.front(), self.held.front()) {
            let next = if accepted.arrival_order < held.arrival_order {
                self.accepted.pop_front()
            } else {
                self.held.pop_front()
            };
            let Some(entry) = next else { break };
            merged.push_back(entry);
        }
        merged.append(&mut self.accepted);
        merged.append(&mut self.held);
        self.accepted = merged;
        Ok(count)
    }

    /// Number of accepted commands awaiting reduction.
    pub fn accepted_len(&self) -> usize {
        self.accepted.len()
    }

    /// Number of source commands held before acceptance.
    pub fn held_len(&self) -> usize {
        self.held.len()
    }
}

impl Default for IngressGate {
    fn default() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }
}

fn is_source(command: &AppCommand) -> bool {
    matches!(
        command,
        AppCommand::SemanticEdit { .. }
            | AppCommand::SemanticUndo { .. }
            | AppCommand::SemanticRedo { .. }
            // ADR-036: a paste transaction is never droppable (annex event-loss classes).
            | AppCommand::Input(InputEvent::Key(_) | InputEvent::Paste(_))
            | AppCommand::Rpc(crate::command::RpcEnvelope {
                request: RpcRequest::ApplyTransaction { .. },
                ..
            })
    )
}
