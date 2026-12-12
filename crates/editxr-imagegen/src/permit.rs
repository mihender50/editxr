//! Single-request consent values for ADR-039 section 3.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

/// Exact logical values shown at confirmation. No normalization occurs here.
/// `confirm` replaces `operation_id` with a fresh process-local identity.
/// Inputs must already satisfy the caller's prompt/options bounds.
#[derive(Clone, PartialEq, Eq)]
pub struct PermitBinding {
    /// Provider host displayed in the preview.
    pub provider_host: String,
    /// Selected model.
    pub model: String,
    /// Exact normalized prompt displayed in the preview.
    pub prompt: String,
    /// Exact selected generation options.
    pub options: PermitOptions,
    /// Exact cost and terms line shown in the confirmation preview.
    pub cost_terms: String,
    /// Destination document identity.
    pub document_id: u64,
    /// Captured document revision.
    pub revision: u64,
    /// Captured insertion anchor identity.
    pub anchor: u64,
    /// Confirmation identity, assigned by the issuer.
    pub operation_id: u64,
}

/// Options are compared exactly, including both aspect and size.
#[derive(Clone, PartialEq, Eq)]
pub struct PermitOptions {
    /// Selected aspect ratio.
    pub aspect: String,
    /// Selected image size.
    pub size: String,
}

impl fmt::Debug for PermitBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PermitBinding([REDACTED])")
    }
}

/// Destination state sampled from the live document immediately before
/// insertion. The orchestrator must build this value from the current document
/// rather than copying the permit's captured binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveDocumentState {
    document_id: u64,
    revision: u64,
    anchor: u64,
}

impl LiveDocumentState {
    /// Capture the current destination identity, revision and insertion anchor.
    #[must_use]
    pub const fn new(document_id: u64, revision: u64, anchor: u64) -> Self {
        Self {
            document_id,
            revision,
            anchor,
        }
    }
}

/// Field classes only: errors never contain request text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PermitField {
    /// Provider host changed.
    ProviderHost,
    /// Model changed.
    Model,
    /// Prompt changed.
    Prompt,
    /// Aspect or size changed.
    Options,
    /// Displayed cost or terms changed.
    CostTerms,
    /// Destination document changed.
    Document,
    /// Document revision changed.
    Revision,
    /// Insertion anchor changed.
    Anchor,
    /// Confirmation identity changed.
    OperationId,
}

/// Fixed rejection classes, without request contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PermitError {
    /// A request field differs from the preview.
    Mismatch(PermitField),
    /// The captured destination is stale.
    Stale(PermitField),
    /// Duplicate-use class for consumers of the permit interface.
    /// This ownership-based `consume` cannot return it in safe Rust; duplicate
    /// use is a compile error instead. The variant is retained by the slice contract.
    AlreadyUsed,
}

impl fmt::Display for PermitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for PermitError {}

/// Trusted in-crate issuer for the later request orchestrator. Only that
/// orchestrator should call `confirm`, after explicit confirmation of the preview.
///
/// External callers cannot mint permits directly:
/// ```compile_fail
/// use editxr_imagegen::{PermitBinding, PermitIssuer};
/// fn mint(binding: PermitBinding) {
///     let _ = PermitIssuer::confirm(binding);
/// }
/// ```
pub struct PermitIssuer;

static NEXT_OPERATION: AtomicU64 = AtomicU64::new(1);

impl PermitIssuer {
    /// Record the orchestrator's confirmed preview and assign a fresh operation
    /// id, replacing even a nonzero supplied id. Kept crate-private so callers
    /// outside the trusted orchestrator cannot mint permits from copied data.
    ///
    /// # Panics
    /// Panics on id exhaustion instead of wrapping and reusing an identity.
    #[must_use]
    pub(crate) fn confirm(mut binding: PermitBinding) -> ImagePermit {
        binding.operation_id = next_id(&NEXT_OPERATION);
        ImagePermit { binding }
    }
}

/// Take the next id; panics instead of wrapping so an id is never reused.
fn next_id(counter: &AtomicU64) -> u64 {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .expect("image operation id exhausted")
}

/// An in-memory permit consumed by value. Rejection also burns this value.
/// Single use applies to this permit, not to copied request contents. The
/// in-crate orchestrator owns fresh human consent; this module does not itself
/// attest that a human confirmed the preview.
///
/// A second submission cannot compile:
/// ```compile_fail
/// use editxr_imagegen::{ImagePermit, LiveDocumentState, PermitBinding};
/// fn reuse(permit: ImagePermit, presented: &PermitBinding, live: &LiveDocumentState) {
///     let _ = permit.consume(presented, live);
///     let _ = permit.consume(presented, live);
/// }
/// ```
/// Permits cannot be cloned or serialized. `Copy` is structurally impossible
/// because the binding owns `String` fields:
/// ```compile_fail
/// use editxr_imagegen::ImagePermit;
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<ImagePermit>();
/// ```
/// ```compile_fail
/// use editxr_imagegen::ImagePermit;
/// fn requires_serialize<T: serde::Serialize>() {}
/// requires_serialize::<ImagePermit>();
/// ```
#[derive(Debug)]
pub struct ImagePermit {
    binding: PermitBinding,
}

/// Confirmed request contents. Construction is restricted to successful consume;
/// this value is neither Clone nor Serialize. Its owned `String` fields make
/// `Copy` structurally impossible. Its accessors expose request data; this type
/// does not enforce the UI or provider dispatch policy.
///
/// ```compile_fail
/// use editxr_imagegen::AuthorizedRequest;
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<AuthorizedRequest>();
/// ```
/// ```compile_fail
/// use editxr_imagegen::AuthorizedRequest;
/// fn requires_serialize<T: serde::Serialize>() {}
/// requires_serialize::<AuthorizedRequest>();
/// ```
#[derive(Debug)]
pub struct AuthorizedRequest {
    binding: PermitBinding,
}

impl AuthorizedRequest {
    /// Read the authorized contents for dispatch. Cloning these contents copies
    /// data, not this value. Only the in-crate orchestrator can mint a replacement
    /// permit, and it must obtain fresh human confirmation before doing so.
    #[must_use]
    pub fn binding(&self) -> &PermitBinding {
        &self.binding
    }

    /// Revalidate destination identity, revision and insertion anchor immediately
    /// before handing the request to insertion. The insertion path should accept
    /// the returned ticket by value so this check cannot be skipped by that API.
    /// This pure type cannot keep an editor lock or prevent the caller from
    /// delaying insertion after validation.
    ///
    /// # Errors
    /// Returns `Stale` if the live destination differs from the confirmed target.
    pub fn into_insertion(self, live: &LiveDocumentState) -> Result<InsertionTicket, PermitError> {
        check_live_destination(&self.binding, live)?;
        Ok(InsertionTicket {
            binding: self.binding,
        })
    }
}

/// A validated request payload produced after the live destination check. The
/// future insertion API should accept this value by ownership. It is deliberately
/// neither Clone nor Serialize, so one validation cannot authorize duplicate or
/// persisted insertions.
///
/// ```compile_fail
/// use editxr_imagegen::InsertionTicket;
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<InsertionTicket>();
/// ```
/// ```compile_fail
/// use editxr_imagegen::InsertionTicket;
/// fn requires_serialize<T: serde::Serialize>() {}
/// requires_serialize::<InsertionTicket>();
/// ```
#[derive(Debug)]
pub struct InsertionTicket {
    binding: PermitBinding,
}

impl InsertionTicket {
    /// Read the authorized request contents for insertion.
    #[must_use]
    pub fn binding(&self) -> &PermitBinding {
        &self.binding
    }
}

fn check_live_destination(
    binding: &PermitBinding,
    live: &LiveDocumentState,
) -> Result<(), PermitError> {
    if binding.document_id != live.document_id {
        return Err(PermitError::Stale(PermitField::Document));
    }
    if binding.revision != live.revision {
        return Err(PermitError::Stale(PermitField::Revision));
    }
    if binding.anchor != live.anchor {
        return Err(PermitError::Stale(PermitField::Anchor));
    }
    Ok(())
}

impl ImagePermit {
    /// Read the exact confirmed binding, including its assigned operation id.
    /// This is a captured snapshot, not the live editor state.
    #[must_use]
    pub fn binding(&self) -> &PermitBinding {
        &self.binding
    }

    /// Consume on first submission. `presented` must be rebuilt from current
    /// request settings and retain this operation id (a defense-in-depth check,
    /// not a consent guarantee). `live` must be sampled from the live destination
    /// at submission; document identity, revision and anchor differences are stale.
    /// Callers should consume before credential lookup or provider dispatch.
    /// `into_insertion` checks live state again after generation latency,
    /// immediately before handing the request to insertion.
    ///
    /// # Errors
    /// Returns `Mismatch` for changed request fields or `Stale` for changed
    /// document identity, revision or anchor. Either rejection burns this permit.
    pub fn consume(
        self,
        presented: &PermitBinding,
        live: &LiveDocumentState,
    ) -> Result<AuthorizedRequest, PermitError> {
        if self.binding.provider_host != presented.provider_host {
            return Err(PermitError::Mismatch(PermitField::ProviderHost));
        }
        if self.binding.model != presented.model {
            return Err(PermitError::Mismatch(PermitField::Model));
        }
        if self.binding.prompt != presented.prompt {
            return Err(PermitError::Mismatch(PermitField::Prompt));
        }
        if self.binding.options != presented.options {
            return Err(PermitError::Mismatch(PermitField::Options));
        }
        if self.binding.cost_terms != presented.cost_terms {
            return Err(PermitError::Mismatch(PermitField::CostTerms));
        }
        if self.binding.document_id != presented.document_id {
            return Err(PermitError::Stale(PermitField::Document));
        }
        if self.binding.revision != presented.revision {
            return Err(PermitError::Stale(PermitField::Revision));
        }
        if self.binding.anchor != presented.anchor {
            return Err(PermitError::Stale(PermitField::Anchor));
        }
        check_live_destination(&self.binding, live)?;
        if self.binding.operation_id != presented.operation_id {
            return Err(PermitError::Mismatch(PermitField::OperationId));
        }
        Ok(AuthorizedRequest {
            binding: self.binding,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANARY: &str = "permit-prompt-canary-471";

    fn binding() -> PermitBinding {
        PermitBinding {
            provider_host: "example.test".into(),
            model: "image-model".into(),
            prompt: CANARY.into(),
            options: PermitOptions {
                aspect: "16:9".into(),
                size: "1K".into(),
            },
            cost_terms: "Estimated cost: $0.04".into(),
            document_id: 7,
            revision: 3,
            anchor: 42,
            operation_id: 0,
        }
    }

    fn live_state(binding: &PermitBinding) -> LiveDocumentState {
        LiveDocumentState::new(binding.document_id, binding.revision, binding.anchor)
    }

    fn consume_at_captured_state(
        permit: ImagePermit,
        presented: &PermitBinding,
    ) -> Result<AuthorizedRequest, PermitError> {
        let live = live_state(permit.binding());
        permit.consume(presented, &live)
    }

    // traceability: F-059-UBI-06 - matching bindings yield the confirmed request.
    #[test]
    fn matching_permit_yields_the_confirmed_request() {
        let permit = PermitIssuer::confirm(binding());
        let presented = permit.binding().clone();
        let request = consume_at_captured_state(permit, &presented).unwrap();
        assert_eq!(request.binding(), &presented);
    }

    // traceability: F-059-UBI-06 - a changed provider host is rejected.
    #[test]
    fn changed_provider_host_is_rejected() {
        let permit = PermitIssuer::confirm(binding());
        let mut presented = permit.binding().clone();
        presented.provider_host = "other.test".into();
        assert_eq!(
            consume_at_captured_state(permit, &presented).unwrap_err(),
            PermitError::Mismatch(PermitField::ProviderHost)
        );
    }

    // traceability: F-059-UBI-06 - a changed model is rejected.
    #[test]
    fn changed_model_is_rejected() {
        let permit = PermitIssuer::confirm(binding());
        let mut presented = permit.binding().clone();
        presented.model = "other-model".into();
        assert_eq!(
            consume_at_captured_state(permit, &presented).unwrap_err(),
            PermitError::Mismatch(PermitField::Model)
        );
    }

    // traceability: F-059-UBI-06 - a changed prompt is rejected.
    #[test]
    fn changed_prompt_is_rejected() {
        let permit = PermitIssuer::confirm(binding());
        let mut presented = permit.binding().clone();
        presented.prompt = "other prompt".into();
        assert_eq!(
            consume_at_captured_state(permit, &presented).unwrap_err(),
            PermitError::Mismatch(PermitField::Prompt)
        );
    }

    // traceability: F-059-UBI-06 - changed options are rejected.
    #[test]
    fn changed_options_is_rejected() {
        let permit = PermitIssuer::confirm(binding());
        let mut presented = permit.binding().clone();
        presented.options = PermitOptions {
            aspect: "1:1".into(),
            size: "2K".into(),
        };
        assert_eq!(
            consume_at_captured_state(permit, &presented).unwrap_err(),
            PermitError::Mismatch(PermitField::Options)
        );
    }

    // traceability: F-059-UBI-06 - changed cost terms are rejected.
    // consume takes ownership on Err too; the compile-fail reuse doctest above verifies
    // that a mismatched permit cannot be submitted a second time.
    #[test]
    fn changed_cost_terms_is_rejected() {
        let permit = PermitIssuer::confirm(binding());
        let mut presented = permit.binding().clone();
        presented.cost_terms = "Estimated cost: $0.40".into();
        assert_eq!(
            consume_at_captured_state(permit, &presented).unwrap_err(),
            PermitError::Mismatch(PermitField::CostTerms)
        );
    }

    // traceability: F-059-UBI-06 - a changed document is rejected.
    #[test]
    fn changed_document_id_is_rejected() {
        let permit = PermitIssuer::confirm(binding());
        let mut presented = permit.binding().clone();
        presented.document_id = 8;
        assert_eq!(
            consume_at_captured_state(permit, &presented).unwrap_err(),
            PermitError::Stale(PermitField::Document)
        );
    }

    // traceability: F-059-UBI-06 - a changed revision is rejected.
    #[test]
    fn changed_revision_is_rejected() {
        let permit = PermitIssuer::confirm(binding());
        let mut presented = permit.binding().clone();
        presented.revision = 4;
        assert_eq!(
            consume_at_captured_state(permit, &presented).unwrap_err(),
            PermitError::Stale(PermitField::Revision)
        );
    }

    // traceability: F-059-UBI-06 - a changed anchor is rejected.
    #[test]
    fn changed_anchor_is_rejected() {
        let permit = PermitIssuer::confirm(binding());
        let mut presented = permit.binding().clone();
        presented.anchor = 43;
        assert_eq!(
            consume_at_captured_state(permit, &presented).unwrap_err(),
            PermitError::Stale(PermitField::Anchor)
        );
    }

    // traceability: F-059-UBI-06 - changed live destination state is rejected.
    #[test]
    fn changed_live_destination_state_is_stale() {
        for (live, expected) in [
            (
                LiveDocumentState::new(8, 3, 42),
                PermitError::Stale(PermitField::Document),
            ),
            (
                LiveDocumentState::new(7, 4, 42),
                PermitError::Stale(PermitField::Revision),
            ),
            (
                LiveDocumentState::new(7, 3, 43),
                PermitError::Stale(PermitField::Anchor),
            ),
        ] {
            let permit = PermitIssuer::confirm(binding());
            let presented = permit.binding().clone();
            assert_eq!(permit.consume(&presented, &live).unwrap_err(), expected);
        }
    }

    // traceability: untraced - ADR-039 permit unit contract; mapping deferred to #471 closeout.
    #[test]
    fn authorized_request_rechecks_live_state_before_insertion() {
        let permit = PermitIssuer::confirm(binding());
        let presented = permit.binding().clone();
        let captured = live_state(&presented);
        let authorized = permit.consume(&presented, &captured).unwrap();
        let ticket = authorized.into_insertion(&captured).unwrap();
        assert_eq!(ticket.binding(), &presented);

        let permit = PermitIssuer::confirm(binding());
        let presented = permit.binding().clone();
        let captured = live_state(&presented);
        let authorized = permit.consume(&presented, &captured).unwrap();
        let stale = LiveDocumentState::new(7, 4, 42);
        assert_eq!(
            authorized.into_insertion(&stale).unwrap_err(),
            PermitError::Stale(PermitField::Revision)
        );
    }

    // traceability: F-059-UBI-06 - a changed operation identity is rejected.
    #[test]
    fn changed_operation_id_is_rejected() {
        let permit = PermitIssuer::confirm(binding());
        let mut presented = permit.binding().clone();
        presented.operation_id = 0;
        assert_eq!(
            consume_at_captured_state(permit, &presented).unwrap_err(),
            PermitError::Mismatch(PermitField::OperationId)
        );
    }

    // traceability: untraced - ADR-039 permit unit contract; mapping deferred to #471 closeout.
    #[test]
    fn either_option_change_is_rejected() {
        for change_size in [false, true] {
            let permit = PermitIssuer::confirm(binding());
            let mut presented = permit.binding().clone();
            if change_size {
                presented.options.size = "2K".into();
            } else {
                presented.options.aspect = "1:1".into();
            }
            assert_eq!(
                consume_at_captured_state(permit, &presented).unwrap_err(),
                PermitError::Mismatch(PermitField::Options)
            );
        }
    }

    // traceability: untraced - ADR-039 permit unit contract; mapping deferred to #471 closeout.
    #[test]
    fn confirmations_assign_distinct_operation_ids() {
        let mut supplied = binding();
        supplied.operation_id = u64::MAX;
        let first = PermitIssuer::confirm(supplied.clone());
        let second = PermitIssuer::confirm(supplied);
        assert_ne!(first.binding().operation_id, u64::MAX);
        assert_ne!(second.binding().operation_id, u64::MAX);
        assert_ne!(first.binding().operation_id, second.binding().operation_id);
        let presented = first.binding().clone();
        assert_eq!(
            consume_at_captured_state(second, &presented).unwrap_err(),
            PermitError::Mismatch(PermitField::OperationId)
        );
        assert!(consume_at_captured_state(first, &presented).is_ok());
    }

    // traceability: untraced - ADR-039 permit unit contract; mapping deferred to #471 closeout.
    #[test]
    fn prompt_diagnostics_are_redacted() {
        let permit = PermitIssuer::confirm(binding());
        let presented = permit.binding().clone();
        assert!(!format!("{presented:?}").contains(CANARY));
        assert!(!format!("{permit:?}").contains(CANARY));
        let authorized = consume_at_captured_state(permit, &presented).unwrap();
        assert!(!format!("{authorized:?}").contains(CANARY));
    }

    // traceability: untraced - ADR-039 permit unit contract; mapping deferred to #471 closeout.
    #[test]
    fn next_id_returns_max_minus_one_then_panics_instead_of_wrapping() {
        let counter = AtomicU64::new(u64::MAX - 1);
        assert_eq!(next_id(&counter), u64::MAX - 1);
        let exhausted = std::panic::catch_unwind(|| next_id(&counter));
        assert!(exhausted.is_err());
        assert_eq!(counter.load(Ordering::Relaxed), u64::MAX);
    }

    // traceability: untraced - ADR-039 permit unit contract; mapping deferred to #471 closeout.
    #[test]
    fn next_id_panics_when_counter_is_already_exhausted() {
        let counter = AtomicU64::new(u64::MAX);
        assert!(std::panic::catch_unwind(|| next_id(&counter)).is_err());
        assert_eq!(counter.load(Ordering::Relaxed), u64::MAX);
    }
}
