//! The advisory watcher (INV-010; F-013; ADR-390-001).
//!
//! The watcher only *notices*; it never reads, reloads, or decides. What a
//! change means is the reducer's call (`AppCommand::FileSystem`); what a
//! change *is* is this module's: a watched path's fingerprint changed
//! ([`FsEvent::Modified`]) or the path went away ([`FsEvent::Removed`]).
//!
//! ADR-390-001 recommends `notify` with degrade-to-poll on failure. Slice 1
//! lands the abstraction and the polling fallback only, so a `notify`-backed
//! watcher can slot in behind the same [`Watcher`] trait without touching the
//! app wiring — and so the polling path, which must exist either way, is
//! exercised first.
//!
//! Portable metadata polling; Unix additionally compares device/inode identity.

use std::collections::BTreeMap;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use editxr_core::command::FsEvent;

/// Modification time and length, plus file identity on Unix.
/// Same-inode rewrites preserving time and length remain invisible. On other
/// platforms the fallback also cannot notice equal-metadata replacements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    identity: (u64, u64),
}

/// A source of advisory filesystem events.
///
/// Implementations are IO workers (ADR-013): the app calls [`Watcher::poll`]
/// from its loop drain and forwards the returned events to the reducer. The
/// trait is intentionally synchronous so the notify-backed implementation and
/// the polling fallback present the same interface.
pub trait Watcher {
    /// One loop tick: whether the implementation actually polled (its interval
    /// elapsed) and the events noticed. Consumers that debounce (F-044) must
    /// count only `polled` ticks, never calls. Never blocks.
    ///
    /// The default wraps [`Watcher::poll`] and reports `polled: true`, which
    /// is right for an implementation without its own interval; one that
    /// rate-limits itself must override this so the debounce stays honest.
    fn poll_tick(&mut self) -> WatchPoll {
        WatchPoll {
            polled: true,
            events: self.poll(),
        }
    }

    /// Events noticed since the last poll, rate-limited by the
    /// implementation's own interval. Never blocks.
    fn poll(&mut self) -> Vec<FsEvent>;
}

/// Result of one [`Watcher::poll_tick`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WatchPoll {
    /// True only when the watcher really inspected the filesystem this tick.
    pub polled: bool,
    /// Events noticed by that inspection.
    pub events: Vec<FsEvent>,
}

/// The polling fallback: stat every tracked path on an interval and diff
/// fingerprints against the last poll.
pub struct PollingWatcher {
    interval: Duration,
    /// Tracked path -> last known fingerprint; `None` means "absent at last
    /// poll", so delete-then-recreate reports `Modified`, not silence.
    tracked: BTreeMap<PathBuf, Option<Fingerprint>>,
    last_poll: Option<Instant>,
}

impl PollingWatcher {
    /// A watcher that stats tracked paths at most once per `interval`.
    #[must_use]
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            tracked: BTreeMap::new(),
            last_poll: None,
        }
    }

    /// Starts watching `path`, recording its current fingerprint (or absence).
    /// The first track also starts the interval clock: a poll immediately
    /// after has nothing new to notice, so it does not stat.
    pub fn track(&mut self, path: &Path) {
        self.last_poll.get_or_insert_with(Instant::now);
        let state = match probe(path) {
            Probe::Present(fp) => Some(fp),
            Probe::Absent => None,
            // Unknown: keep a prior entry's fingerprint; a new path starts absent.
            Probe::Unknown => self.tracked.get(path).copied().flatten(),
        };
        self.tracked.insert(path.to_path_buf(), state);
    }

    /// Stops watching `path`. No event is emitted for the untrack itself.
    pub fn untrack(&mut self, path: &Path) {
        self.tracked.remove(path);
    }
}

impl Watcher for PollingWatcher {
    fn poll(&mut self) -> Vec<FsEvent> {
        self.poll_tick().events
    }

    fn poll_tick(&mut self) -> WatchPoll {
        let now = Instant::now();
        if let Some(last) = self.last_poll {
            if now.duration_since(last) < self.interval {
                return WatchPoll::default();
            }
        }
        self.last_poll = Some(now);

        let mut events = Vec::new();
        for (path, known) in &mut self.tracked {
            let current = match probe(path) {
                Probe::Present(fp) => Some(fp),
                Probe::Absent => None,
                // Unknown (e.g. permission error): no event, keep the fingerprint.
                Probe::Unknown => continue,
            };
            if current == *known {
                continue;
            }
            // Absent -> present is a recreate: the buffer is stale, which is
            // Modified's meaning. Present -> absent is Removed. The reducer
            // decides what either means for the open buffer (F-013-UNW-01).
            let event = match current {
                Some(_) => FsEvent::Modified(path.clone()),
                None => FsEvent::Removed(path.clone()),
            };
            *known = current;
            events.push(event);
        }
        WatchPoll {
            polled: true,
            events,
        }
    }
}

/// Outcome of one stat of a tracked path.
enum Probe {
    /// A plain file with this metadata fingerprint.
    Present(Fingerprint),
    /// Not found, not-a-directory, or not a plain file.
    Absent,
    /// Any other stat error (permission, EIO, unmounted share): the file may
    /// still exist, so the caller must not infer a deletion.
    Unknown,
}

fn probe(path: &Path) -> Probe {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        // A parent replaced by a file (ENOTDIR) is a definite absence, not transient.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Probe::Absent
        }
        Err(_) => return Probe::Unknown,
    };
    if !meta.is_file() {
        return Probe::Absent;
    }
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    Probe::Present(Fingerprint {
        modified: mtime,
        len: meta.len(),
        #[cfg(unix)]
        identity: (meta.dev(), meta.ino()),
    })
}

#[cfg(all(test, unix))]
#[path = "watcher_replacement_identity_tests.rs"]
mod watcher_replacement_identity_tests;
