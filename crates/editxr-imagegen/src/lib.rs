//! AI image generation (ADR-471): credential helper, Gemini provider, safe
//! output writer and worker.
//!
//! This crate contains no `unsafe` (the workspace forbids it). Everything that
//! needs it lives in vetted crates recorded in `docs/dependencies/DEP-010`.

pub mod credential;
pub mod image_check;
pub mod lookup_slot;
pub mod output;
pub mod permit;
pub mod provider;
pub mod reference;
pub mod seam;
pub mod secret;
pub mod transport;
pub mod worker;

pub use credential::{
    CredentialError, CredentialHelper, KeySource, KeyStatus, KeyStore, KeyringStore, StoreError,
    ENV_VAR, KEYRING_SERVICE,
};
pub use lookup_slot::{Clock, LookupError, LookupSlot, LookupTicket, SystemClock, DEFAULT_STALL};
pub use reference::{display_safe, image_reference, ReferenceError};
pub use seam::{
    CancelFlag, FixtureProvider, GeminiProvider, ImageError, ImageProvider, ImageRequest,
    ProviderSelection, StubProvider,
};
pub use secret::{sanitize_display, ApiKey};
pub use worker::{
    CancelOutcome, ConsentGate, ConsentNotice, ConsentTerms, ConsentToken, GenerateJob,
    ImageWorker, JobHandle, SavedImage, WorkerConfig, WorkerError,
};

pub use permit::{
    AuthorizedRequest, ImagePermit, InsertionTicket, LiveDocumentState, PermitBinding, PermitError,
    PermitField, PermitIssuer, PermitOptions,
};

#[cfg(test)]
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;
