//! Minting the identity values one production open hands the reducer.
//!
//! `AppCommand::OpenInstalled` (`editxr-core/src/command.rs`) carries a
//! [`DocumentKey`] and a [`PathKey`], and `reduce` refuses either one that
//! has not **strictly** advanced past what it last accepted
//! (`editxr-core/src/reducer.rs:421-424`). Nothing upstream of the reducer
//! previously minted those values at all; this module is that minter.

use std::path::PathBuf;

use editxr_core::command::OpenLoaded;
use editxr_core::state::{DocumentKey, PathKey};
use editxr_document::{AnchorTable, DocumentState};

use crate::session::Session;

/// Mints the identity values one editor process hands the reducer on every
/// open: a fixed `editor_instance_id`, and an `open_generation` /
/// `path_generation` pair that strictly advance on each mint.
///
/// # How `editor_instance_id` is produced, and what that does and does not
/// guarantee
///
/// It combines the OS process id (high 64 bits) with the current time in
/// nanoseconds since the Unix epoch (low 64 bits), both read once, here, when
/// the sequence is constructed — the same composition `editxr-fs` already
/// uses for its temp-file names (`save.rs`, `recovery.rs`), so this adds no
/// new technique and no new dependency.
///
/// That is enough for what the reducer actually needs: **stability for the
/// life of one process**. It is captured once and never recomputed, so every
/// value this sequence mints carries the same `editor_instance_id`, and
/// `reduce` rejects a later open whose `DocumentKey` names a different one
/// (`editxr-core/src/reducer.rs:415-419`, "foreign editor instance").
///
/// It is **not** a cryptographic or globally unique identifier: a clock with
/// coarse resolution, or a pid reused within the same tick, could in
/// principle collide with a previous run, and nothing here would detect
/// that. Nothing in this crate depends on global uniqueness — only on one
/// process consistently naming itself the same way for as long as it runs.
#[derive(Debug)]
pub struct OpenSequence {
    editor_instance_id: u128,
    last_open_generation: u64,
    last_path_generation: u64,
}

impl OpenSequence {
    /// Starts a new minting sequence for this process.
    ///
    /// `open_generation` and `path_generation` both start below 1, so the
    /// first mint from a fresh sequence already satisfies the reducer's
    /// `> 0` floor (`EditorState::default()` starts both of the reducer's own
    /// high-water marks at 0, and `reduce` rejects anything `<=` them).
    #[must_use]
    pub fn new() -> Self {
        Self {
            editor_instance_id: fresh_editor_instance_id(),
            last_open_generation: 0,
            last_path_generation: 0,
        }
    }

    /// True while both generations can still advance to a value the reducer
    /// accepts (it refuses `u64::MAX`). A tab open checks this first.
    #[must_use]
    pub fn can_mint(&self) -> bool {
        self.last_open_generation < u64::MAX - 1 && self.last_path_generation < u64::MAX - 1
    }

    /// Test hook: park the sequence at its bound.
    #[cfg(test)]
    pub(crate) fn exhaust_for_test(&mut self) {
        self.last_open_generation = u64::MAX - 1;
    }

    /// Mints the next open generation: strictly greater than every value
    /// this sequence has minted before.
    fn next_open_generation(&mut self) -> u64 {
        self.last_open_generation += 1;
        self.last_open_generation
    }

    /// Mints the next path generation: strictly greater than every value
    /// this sequence has minted before.
    fn next_path_generation(&mut self) -> u64 {
        self.last_path_generation += 1;
        self.last_path_generation
    }
}

impl Default for OpenSequence {
    fn default() -> Self {
        Self::new()
    }
}

/// Combines the process id and the current time into one value stable for
/// this process's life. See [`OpenSequence`]'s doc comment for what that
/// does and does not guarantee.
fn fresh_editor_instance_id() -> u128 {
    let pid = u128::from(std::process::id());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // Masked, not cast, so this never trips `clippy::cast_possible_truncation`:
    // the low 64 bits are exactly what the shift below leaves room for.
    (pid << 64) | (nanos & u128::from(u64::MAX))
}

/// Builds one reducer-ready [`OpenLoaded`] from an already-open [`Session`].
///
/// # Why this takes a `Session`, not a path
///
/// Production needs both a `Session` (for `EditorApp` to keep editing
/// through) and an `EditorState` built from the same bytes. Loading the path
/// a second time here, independently of the `Session`'s own load, would be
/// two separate disk reads of the same file — reads that can observe
/// different bytes if something writes to the file between them — and would
/// risk handing the reducer an `OpenLoaded` that silently disagrees with the
/// `Session` sitting next to it. Taking the already-loaded `Session` instead
/// means there is exactly one read: `rope` is cloned from
/// `session.document()`'s own canonical rope, never re-read from disk.
///
/// `anchors` is always [`AnchorTable::new`] — nothing on disk produces
/// anchors, so an empty table is the only honest value for a fresh open.
#[must_use]
pub fn open_loaded(
    session: &Session,
    document: &DocumentState,
    seq: &mut OpenSequence,
    read_only: bool,
) -> OpenLoaded {
    let canonical_path: PathBuf = session.resolved_path().to_path_buf();
    OpenLoaded {
        document_key: DocumentKey {
            editor_instance_id: seq.editor_instance_id,
            open_generation: seq.next_open_generation(),
        },
        path_key: PathKey {
            canonical_path,
            path_generation: seq.next_path_generation(),
        },
        identity: session.identity().to_disk_identity(),
        // The document `Session::open` just handed out — the bytes `load`
        // read, on their way to becoming the document of record. Since B6
        // there is no second copy to take them from by mistake: `Session`
        // holds none.
        rope: document.rope().clone(),
        anchors: AnchorTable::new(),
        read_only,
    }
}
