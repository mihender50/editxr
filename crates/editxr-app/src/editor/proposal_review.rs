//! Minimal keyboard review of pending agent proposals (F-026, #418).
//!
//! The overlay shows one proposal at a time with its operations as a diff
//! preview. `a` accepts it through the normal typed-edit path, so it is one
//! revision bump and one undo step and still refused in a read-only document;
//! `r` rejects it; Left/Right pick another; Up/Down/PgUp/PgDn scroll; Esc
//! closes. The selection is the proposal's id, never a list index, so an eviction
//! or removal between what the human saw and the key press cannot retarget a
//! decision: a missing id refuses it. Nothing here touches the agent write grant: a proposal is only ever
//! applied by a human key press, and the socket has no accept method.

use super::{render_scrolling_dialog, EditorApp, Frame};
use editxr_core::audit_policy;
use editxr_core::theme::{ColorMode, Theme};
use editxr_ipc::{AuditCategory, AuditEventInput};

impl EditorApp {
    /// Whether `proposal` no longer describes the open document.
    pub(super) fn proposal_is_stale(
        &self,
        proposal: &editxr_core::state::PendingAgentProposal,
    ) -> bool {
        proposal.transaction.base_revision != self.editor_state.document.revision()
            || Some(proposal.document_key) != self.editor_state.document_key
            || proposal.path_key != self.editor_state.path_key
            || proposal.workspace_id != self.editor_state.workspace_id().unwrap_or("default")
    }

    pub(super) fn open_proposal_review(&mut self) {
        let Some(first) = self.editor_state.agent_proposals.first() else {
            self.notification = Some("No pending proposals".to_owned());
            return;
        };
        self.proposal_review = Some(first.id);
        self.notification = None;
        self.view_offsets.overlay_scroll = 0;
    }

    /// Position of the proposal the overlay is showing, or `None` once it left the list.
    fn review_index(&self) -> Option<usize> {
        let id = self.proposal_review?;
        self.editor_state
            .agent_proposals
            .iter()
            .position(|p| p.id == id)
    }

    /// Handles a key while the review overlay is up, returning whether it did.
    /// The overlay owns the keyboard, like the audit overlay it sits beside.
    pub(super) fn try_proposal_review_key(&mut self, key: &str) -> bool {
        if self.proposal_review.is_none() {
            return false;
        }
        let count = self.editor_state.agent_proposals.len();
        match key {
            "esc" | "ctrl+g" | "ctrl+c" => self.close_proposal_review(),
            "left" | "right" | "h" | "l" if count > 0 => {
                // A vanished selection restarts from the first (right/l) or last (left/h) proposal.
                let next = match (self.review_index(), matches!(key, "right" | "l")) {
                    (Some(i), true) => (i + 1) % count,
                    (Some(i), false) => (i + count - 1) % count,
                    (None, true) => 0,
                    (None, false) => count - 1,
                };
                self.proposal_review = Some(self.editor_state.agent_proposals[next].id);
                self.view_offsets.overlay_scroll = 0;
            }
            "a" => self.decide_proposal(true),
            "r" => self.decide_proposal(false),
            _ => {
                let total = self.proposal_review_lines().len();
                self.scroll_overlay(key, total);
            }
        }
        true
    }

    fn close_proposal_review(&mut self) {
        self.proposal_review = None;
        self.view_offsets.overlay_scroll = 0;
    }

    /// Accepts (`accept`) or rejects the proposal the overlay is showing, resolved by id.
    fn decide_proposal(&mut self, accept: bool) {
        let Some(index) = self.review_index() else {
            // The shown proposal left the list (evicted or removed): decide nothing.
            let gone = self.proposal_review.unwrap_or_default();
            self.notification = Some(format!("Proposal #{gone} changed: pick again"));
            match self.editor_state.agent_proposals.first() {
                Some(first) => {
                    self.proposal_review = Some(first.id);
                    self.view_offsets.overlay_scroll = 0;
                }
                None => self.close_proposal_review(),
            }
            return;
        };
        let proposal = self.editor_state.agent_proposals[index].clone();
        if accept {
            if self.readonly {
                let message = "Cannot edit: document is read-only";
                self.notification = Some(message.into());
                self.record_readonly_denial(message, "proposal.accept");
                return;
            }
            if self.proposal_is_stale(&proposal) {
                // Short on purpose: the status row cuts a long notice.
                self.notification = Some(format!("Stale #{}: reject it", proposal.id));
                return;
            }
            if !self.commit_semantic_edit(proposal.transaction.clone(), Vec::new()) {
                self.notification = Some(format!("Not applied #{}", proposal.id));
                return;
            }
        }
        self.editor_state
            .agent_proposals
            .retain(|p| p.id != proposal.id);
        let operation = format!("proposal #{} by {:?}", proposal.id, proposal.author.0);
        let event = audit_policy::approval_event(&operation, 1.0, accept);
        let document = self.audit_workspace_id();
        let revision = self.editor_state.document.revision().get();
        self.audit_manager.record_event(AuditEventInput {
            timestamp_secs: Self::audit_timestamp_secs(),
            category: AuditCategory::ApprovalDecision,
            // The proposal author is the subject of the decision, not its actor.
            agent_id: None,
            workspace_id: &document,
            buffer_revision: Some(revision),
            action: &event.action,
            details: &event.details,
        });
        self.notification = Some(if accept {
            format!("Accepted #{}", proposal.id)
        } else {
            format!("Rejected #{}", proposal.id)
        });
        if self.editor_state.agent_proposals.is_empty() {
            self.close_proposal_review();
        } else {
            let next = index.min(self.editor_state.agent_proposals.len() - 1);
            self.proposal_review = Some(self.editor_state.agent_proposals[next].id);
            self.view_offsets.overlay_scroll = 0;
        }
    }

    /// The overlay body: the selected proposal and every operation it holds.
    pub(super) fn proposal_review_lines(&self) -> Vec<String> {
        let count = self.editor_state.agent_proposals.len();
        let Some(selected) = self.review_index() else {
            return vec![
                match self.proposal_review {
                    Some(id) => format!("Proposal #{id} is no longer pending"),
                    None => "No pending proposals".to_owned(),
                },
                "[Left/Right pick another  Esc close]".to_owned(),
            ];
        };
        let proposal = &self.editor_state.agent_proposals[selected];
        let stale = self.proposal_is_stale(proposal);
        let mut lines = vec![
            format!("Proposal review {}/{}", selected + 1, count),
            format!(
                "{} proposal #{} by {:?}: revision {}, {} operations (not applied)",
                if stale { "Stale" } else { "Pending" },
                proposal.id,
                proposal.author.0,
                proposal.transaction.base_revision.get(),
                proposal.transaction.ops.len()
            ),
        ];
        // Bounded: a stored transaction holds at most MAX_OPS_PER_TRANSACTION ops.
        for op in proposal
            .transaction
            .ops
            .iter()
            .take(editxr_document::MAX_OPS_PER_TRANSACTION)
        {
            lines.extend(Self::proposal_operation_lines(op));
        }
        lines.push(if stale {
            "[stale: r reject]".to_owned()
        } else {
            "[a accept  r reject]".to_owned()
        });
        lines.push("[Left/Right select  Esc close]".to_owned());
        lines
    }

    pub(super) fn render_proposal_review(
        &self,
        frame: &mut Frame,
        width: u16,
        height: u16,
        theme: &Theme,
        mode: ColorMode,
    ) {
        render_scrolling_dialog(
            frame,
            &self.proposal_review_lines(),
            width,
            height,
            self.view_offsets.overlay_scroll,
            theme,
            mode,
        );
    }
}

#[cfg(test)]
#[path = "proposal_review_h_l_tests.rs"]
mod proposal_review_h_l_tests;

#[cfg(test)]
#[path = "proposal_review_ctrl_g_cancel_tests.rs"]
mod proposal_review_ctrl_g_cancel_tests;

#[cfg(test)]
#[path = "proposal_review_ctrl_c_cancel_tests.rs"]
mod proposal_review_ctrl_c_cancel_tests;
