//! Unforgeable in-process capability for `--web` write and snapshot requests
//! (`F-060-UBI-40`, `A-05`, `D-INTERFACES.md` §3).
//!
//! [`WebWriteCapability`] has a private inner nonce, no [`Default`], and no
//! public constructor. It is minted solely by [`EditorState::enable_web_session`](crate::EditorState::enable_web_session)
//! and verified solely by [`EditorState::verify_web_capability`](crate::EditorState::verify_web_capability).

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_CAPABILITY_NONCE: AtomicU64 = AtomicU64::new(1);

/// Opaque capability proving an `RpcRequest::Web*` originated from the live
/// `--web` adapter started by this editor process (`F-060-UBI-40`, `A-05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebWriteCapability(u64);

impl WebWriteCapability {
    pub(crate) fn mint() -> Self {
        Self(NEXT_CAPABILITY_NONCE.fetch_add(1, Ordering::Relaxed))
    }
}

/// Opaque slot stored on [`EditorState`](crate::EditorState) that holds the
/// currently active [`WebWriteCapability`] without exposing it to external
/// crates or `Debug` output.
#[derive(Default)]
pub struct WebSessionCapabilitySlot(Option<WebWriteCapability>);

impl fmt::Debug for WebSessionCapabilitySlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_some() {
            f.write_str("WebSessionCapabilitySlot(active)")
        } else {
            f.write_str("WebSessionCapabilitySlot(inactive)")
        }
    }
}

impl WebSessionCapabilitySlot {
    pub(crate) fn enable(&mut self) -> WebWriteCapability {
        let cap = WebWriteCapability::mint();
        self.0 = Some(cap);
        cap
    }

    pub(crate) fn disable(&mut self) {
        self.0 = None;
    }

    pub(crate) fn verify(&self, cap: WebWriteCapability) -> bool {
        self.0 == Some(cap)
    }
}

#[cfg(test)]
mod tests {
    use crate::EditorState;

    // traceability: F-060 - F-060-UBI-40 WebWriteCapability minting, verification, rotation, and revocation
    // mutant: accept any WebWriteCapability regardless of session state or owner
    #[test]
    fn web_write_capability_is_session_bound_rotatable_and_revocable() {
        let mut state_a = EditorState::default();
        let mut state_b = EditorState::default();

        let cap_a1 = state_a.enable_web_session();
        assert!(state_a.verify_web_capability(cap_a1));
        assert!(
            !state_b.verify_web_capability(cap_a1),
            "capability from state A must not authorize state B"
        );

        let cap_b = state_b.enable_web_session();
        assert_ne!(cap_a1, cap_b, "each session mints a distinct nonce");
        assert!(state_b.verify_web_capability(cap_b));
        assert!(!state_a.verify_web_capability(cap_b));

        // Re-enabling rotates the nonce and invalidates the older capability
        let cap_a2 = state_a.enable_web_session();
        assert_ne!(cap_a1, cap_a2);
        assert!(!state_a.verify_web_capability(cap_a1));
        assert!(state_a.verify_web_capability(cap_a2));

        // Debug representation on EditorState slot must not expose raw nonce
        let dbg = format!("{:?}", state_a.web_session_capability);
        assert_eq!(dbg, "WebSessionCapabilitySlot(active)");

        // Disabling revokes the active capability immediately
        state_a.disable_web_session();
        assert!(!state_a.verify_web_capability(cap_a2));
        assert_eq!(
            format!("{:?}", state_a.web_session_capability),
            "WebSessionCapabilitySlot(inactive)"
        );
    }
}
