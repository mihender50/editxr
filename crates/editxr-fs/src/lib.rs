//! `editxr-fs`
//!
//! The filesystem half of open and save (spec §16-§17; F-001, F-002).
//!
//! **Minimum-usable-editor scope.** This crate delivers: resolve a path, read
//! it, hand the bytes to `editxr-document` to decode, record what the file was,
//! and replace it atomically on save without ever leaving the target in a
//! partial state. The advisory watcher (INV-010) exists as the [`watch`]
//! abstraction and its polling fallback (F-013 slice 1, ADR-390-001), but it
//! is **not started**: nothing in the app constructs or polls it yet, and
//! crash recovery named in the Wave 0 skeleton is not here either.
//!
//! The shared workspace document index ([`workspace_index`], DOCS-05 #1419)
//! is the `workspace_inventory` owner named by FOUND-01. It is a library
//! only: no shipping code constructs it yet.
//!
//! # What this crate deliberately does not do
//!
//! **It decodes nothing and encodes nothing.** [`editxr_document::DocumentRope`]
//! already owns BOM detection, the UTF-16/UTF-32 rejection, UTF-8 validation,
//! line-ending detection, and the re-emission of all of it on write. This crate
//! calls `from_bytes` and `write_to` and holds no opinion of its own. A second
//! implementation of encoding fidelity living here would be a second answer to
//! a question that already has one, and the two would drift apart the first
//! time either changed.
//!
//! # The promise every error makes
//!
//! Every [`FsError`] means **the target file is exactly as it was**. A failed
//! open constructs no document (F-001-UNW-01); a failed save writes nothing and
//! leaves no temporary behind (F-002-UNW-01). That is what lets a caller treat
//! any `Err` from here as "nothing moved" and leave `saved_revision` alone.
//!
//! # Traceability
//!
//! F-001 and F-002 remain **`not_started`** in the feature manifest, and that is
//! the honest label: several of their clauses are about keyboard state during
//! load, conservative projection on a parse failure, and reconciling an
//! asynchronous save against a live revision — none of which is filesystem
//! work, and none of which this crate can prove. The clauses this crate *does*
//! prove carry their tests in `spec/traceability/features.yaml`.

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-fs";

pub mod error;
pub mod export;
pub mod html_preview;
pub mod identity;
pub mod load;
pub mod recovery;
pub mod save;
pub mod sha256;
pub mod watch;
pub mod workspace_index;

pub use error::{FsError, NotAFileKind};
pub use identity::FileIdentity;
pub use load::{load, LoadedFile, MAX_OPEN_BYTES};
pub use recovery::{
    read_recovery_envelope, write_recovery_envelope, RecoveryEnvelope, RecoveryEnvelopeHeader,
    RecoveryError, CURRENT_SCHEMA_VERSION, HEADER_REGION_SIZE, RECOVERY_MAGIC,
};
pub use save::{save, save_new_noclobber, Expected};
pub use watch::{PollingWatcher, WatchPoll, Watcher};

#[cfg(test)]
mod testutil;

#[cfg(test)]
mod identity_tests;

#[cfg(test)]
mod load_tests;

#[cfg(test)]
mod recovery_tests;

#[cfg(test)]
mod save_tests;

#[cfg(test)]
mod watch_tests;

#[cfg(test)]
mod workspace_index_tests;

#[cfg(test)]
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;
