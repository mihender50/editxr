//! Bounded text change feed ring and batch message types (`F-060-EVT-24`,
//! `D-INTERFACES.md` §3).
//!
//! Pure in-memory data structures enforcing the 1024-entry and 4 MiB change-text
//! caps.

use std::collections::VecDeque;

use editxr_document::ClientId;

use crate::client_text::ClientChange;

/// Maximum number of entries retained in a [`FeedRing`].
pub const FEED_RING_ENTRIES: usize = 1024;

/// Maximum total inserted change text retained in a [`FeedRing`] (4 MiB).
pub const FEED_RING_BYTES: usize = 4 * 1024 * 1024;

/// Provenance of one committed entry on the web change feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedOrigin {
    /// Local terminal typing or command.
    Terminal,
    /// Socket/MCP/agent client edit.
    Agent(ClientId),
    /// Browser web session edit.
    Web(ClientId),
    /// Editor Undo commit.
    Undo,
    /// Editor Redo commit.
    Redo,
    /// Any other commit origin.
    Other,
}

/// One committed revision on the web text change feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedEntry {
    /// Committed buffer revision (`previous + 1`).
    pub revision: u64,
    /// Origin of the commit.
    pub origin: FeedOrigin,
    /// Client LF UTF-16 changes applied by this commit.
    pub changes: Vec<ClientChange>,
}

/// Why the web adapter must send `reset` with a fresh snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetReason {
    /// Document reloaded in place (`F-060-EVT-17`).
    Reload,
    /// Document instance replaced (`F-060-EVT-17`).
    Replaced,
    /// Crash recovery restored a different document state (`F-060-EVT-17`).
    Recovered,
    /// Commit log or bounded 64-batch bridge channel overflowed (`F-060-UNW-51`).
    Overflow,
    /// Reconnecting client's revision fell behind the oldest ring entry (`F-060-EVT-24`).
    Behind,
    /// Committed client-coordinate changes diverged from the pushed changes (`F-060-EVT-28`).
    Divergence,
    /// Editor failed to answer an offset edit within 2 s (`F-060-UNW-36`).
    ReplyTimeout,
}

/// Batch sent from `WebBridge` on the editor thread to the `editxr-web` adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedBatch {
    /// Consecutive committed entries for the same document generation.
    Entries {
        /// Document generation these entries belong to.
        generation: u64,
        /// Dense ordered entries.
        entries: Vec<FeedEntry>,
    },
    /// Document generation changed or feed overflowed; adapter must fetch a snapshot and reset.
    Reset {
        /// New document generation.
        generation: u64,
        /// Current document revision at reset time.
        revision: u64,
        /// Reason for the reset.
        reason: ResetReason,
    },
    /// Bound document closed, tab switched, or document exceeded 1 MiB.
    Closed {
        /// Human-readable reason forwarded in the wire `closed` message.
        reason: String,
    },
}

/// Outcome of querying [`FeedRing::since`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingRead {
    /// Contiguous entries strictly newer than the requested revision.
    Entries(Vec<FeedEntry>),
    /// Requested revision is older than the ring window (or out of sync); caller must `reset`.
    Behind,
    /// Requested revision already matches the newest revision in the ring.
    UpToDate,
}

/// Bounded FIFO ring retaining recent [`FeedEntry`] values up to
/// [`FEED_RING_ENTRIES`] entries and [`FEED_RING_BYTES`] of change text.
#[derive(Debug, Clone, Default)]
pub struct FeedRing {
    entries: VecDeque<(FeedEntry, usize)>,
    total_bytes: usize,
    newest_revision: Option<u64>,
}

impl FeedRing {
    /// Creates an empty [`FeedRing`].
    pub const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            total_bytes: 0,
            newest_revision: None,
        }
    }

    /// Number of entries currently stored in the ring.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the ring currently holds zero entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total change-text bytes currently stored in the ring.
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Appends `entry`, evicting oldest entries so both [`FEED_RING_ENTRIES`]
    /// and [`FEED_RING_BYTES`] bounds hold.
    pub fn push(&mut self, entry: FeedEntry) {
        let entry_bytes: usize = entry
            .changes
            .iter()
            .fold(0usize, |acc, c| acc.saturating_add(c.insert.len()));
        self.newest_revision = Some(entry.revision);

        if entry_bytes > FEED_RING_BYTES {
            self.entries.clear();
            self.total_bytes = 0;
            return;
        }

        while self.entries.len() >= FEED_RING_ENTRIES
            || self.total_bytes.saturating_add(entry_bytes) > FEED_RING_BYTES
        {
            let Some((_, dropped_bytes)) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(dropped_bytes);
        }

        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.entries.push_back((entry, entry_bytes));
    }

    /// Empties the ring (used on `reset` and document detach, `F-060-EVT-17`).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
        self.newest_revision = None;
    }

    /// Returns entries strictly after `revision`, [`RingRead::UpToDate`] when
    /// already current, or [`RingRead::Behind`] when `revision` is older than
    /// the retained window (`F-060-EVT-24`).
    pub fn since(&self, revision: u64) -> RingRead {
        let Some(newest) = self.newest_revision else {
            return RingRead::UpToDate;
        };
        if revision == newest {
            return RingRead::UpToDate;
        }
        if revision > newest {
            return RingRead::Behind;
        }
        let Some((oldest, _)) = self.entries.front() else {
            return RingRead::Behind;
        };
        if revision.saturating_add(1) < oldest.revision {
            return RingRead::Behind;
        }
        let mut out = Vec::new();
        let mut expected_next = revision.saturating_add(1);
        for (entry, _) in &self.entries {
            if entry.revision <= revision {
                continue;
            }
            if entry.revision != expected_next {
                return RingRead::Behind;
            }
            out.push(entry.clone());
            expected_next = expected_next.saturating_add(1);
        }
        if out.is_empty() {
            RingRead::Behind
        } else {
            RingRead::Entries(out)
        }
    }

    /// Newest revision seen by the ring since creation or the last [`Self::clear`].
    pub const fn newest_revision(&self) -> Option<u64> {
        self.newest_revision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(rev: u64, insert: String) -> FeedEntry {
        FeedEntry {
            revision: rev,
            origin: FeedOrigin::Terminal,
            changes: vec![ClientChange {
                from: 0,
                to: 0,
                insert,
            }],
        }
    }

    // traceability: F-060 - F-060-EVT-24 U5 FeedRing entry cap (1024), byte cap (4 MiB), since(), and clear()
    // mutant: M3 keep ring entries past 4 MiB byte cap in FeedRing::push
    #[test]
    fn feed_ring_enforces_entry_and_byte_caps_and_clear() {
        let mut ring = FeedRing::new();
        assert!(ring.is_empty());
        assert_eq!(ring.newest_revision(), None);
        assert_eq!(ring.since(0), RingRead::UpToDate);

        // Push 1..=3 and check contiguous reads from 0, 1, 2, 3
        for rev in 1..=3 {
            ring.push(entry(rev, format!("r{rev}")));
        }
        assert_eq!(ring.newest_revision(), Some(3));
        assert_eq!(ring.since(3), RingRead::UpToDate);
        assert_eq!(ring.since(4), RingRead::Behind);
        match ring.since(0) {
            RingRead::Entries(v) => {
                assert_eq!(v.len(), 3);
                assert_eq!(v[0].revision, 1);
                assert_eq!(v[2].revision, 3);
            }
            other => panic!("expected 3 entries from rev 0, got {other:?}"),
        }
        match ring.since(1) {
            RingRead::Entries(v) => {
                assert_eq!(v.len(), 2);
                assert_eq!(v[0].revision, 2);
            }
            other => panic!("expected 2 entries from rev 1, got {other:?}"),
        }

        // Entry cap: push up to 1025 (evicts rev 1, oldest is now 2)
        for rev in 4..=1025 {
            ring.push(entry(rev, "x".into()));
        }
        assert_eq!(ring.len(), FEED_RING_ENTRIES);
        assert_eq!(ring.newest_revision(), Some(1025));
        assert_eq!(ring.since(0), RingRead::Behind);
        match ring.since(1) {
            RingRead::Entries(v) => {
                assert_eq!(v.len(), FEED_RING_ENTRIES);
                assert_eq!(v[0].revision, 2);
                assert_eq!(v.last().unwrap().revision, 1025);
            }
            other => panic!("expected 1024 entries from rev 1, got {other:?}"),
        }

        // Clear resets ring completely
        ring.clear();
        assert!(ring.is_empty());
        assert_eq!(ring.total_bytes(), 0);
        assert_eq!(ring.newest_revision(), None);
        assert_eq!(ring.since(1025), RingRead::UpToDate);

        // Byte cap (4 MiB): push five 1 MiB entries -> total_bytes <= 4 MiB, oldest evicted
        let one_mib = "a".repeat(1024 * 1024);
        for rev in 1..=5 {
            ring.push(entry(rev, one_mib.clone()));
        }
        assert!(
            ring.total_bytes() <= FEED_RING_BYTES,
            "ring bytes {} exceeded cap {}",
            ring.total_bytes(),
            FEED_RING_BYTES
        );
        assert_eq!(ring.len(), 4);
        assert_eq!(ring.since(0), RingRead::Behind);
        match ring.since(1) {
            RingRead::Entries(v) => {
                assert_eq!(v.len(), 4);
                assert_eq!(v[0].revision, 2);
                assert_eq!(v[3].revision, 5);
            }
            other => panic!("expected entries 2..=5, got {other:?}"),
        }

        // Single entry larger than 4 MiB evicts all entries and marks older clients Behind
        ring.push(entry(6, "z".repeat(FEED_RING_BYTES + 1)));
        assert!(ring.is_empty());
        assert_eq!(ring.total_bytes(), 0);
        assert_eq!(ring.newest_revision(), Some(6));
        assert_eq!(ring.since(5), RingRead::Behind);
        assert_eq!(ring.since(6), RingRead::UpToDate);
    }
}
