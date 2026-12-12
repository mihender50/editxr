//! Coalesced local Git context reads, never on the terminal input thread.
//!
//! One worker, one outstanding request, capacity-one channels. A stalled read
//! marks the refresh deferred after 100 ms and retains its slot until it
//! returns, while leaving the current display intact. The worker is detached:
//! neither a tick nor editor shutdown joins filesystem IO.
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(1);
const DEADLINE: Duration = Duration::from_millis(100);
type Query = Box<dyn Fn(&Path) -> Result<Option<String>, ()> + Send + 'static>;
const DISCONNECT_RESTARTS: u8 = 1;

const MAX_INDEX_BYTES: usize = 64 * 1024;
const CONFIG_PROBE_BYTES: usize = 1024 * 1024;

fn parse_index_status(output: &[u8], relative: &str) -> Result<&'static str, ()> {
    if output.len() > MAX_INDEX_BYTES {
        return Err(());
    }
    if output.is_empty() {
        return Ok("clean");
    }
    if output.len() < 5
        || output[2] != b' '
        || output.last() != Some(&0)
        || output[3..output.len() - 1] != *relative.as_bytes()
    {
        return Err(());
    }
    match [output[0], output[1]] {
        [b'?', b'?'] => Ok("untracked"),
        [b'!', b'!'] => Ok("ignored"),
        [b'D' | b'U', b'D'] | [b'A' | b'D' | b'U', b'U'] | [b'U' | b'A', b'A'] => Ok("conflict"),
        [x, y] if b" MADT".contains(&x) && b" MADT".contains(&y) => match (x != b' ', y != b' ') {
            (true, true) => Ok("staged+unstaged"),
            (true, false) => Ok("staged"),
            (false, true) => Ok("unstaged"),
            (false, false) => Err(()),
        },
        _ => Err(()),
    }
}

/// Wall-clock budget for each git child of one index query (`AUD-GIT-01`, `A3`).
const QUERY_DEADLINE: Duration = Duration::from_secs(5);
/// The empty tree: with `--attr-source` it makes git read no `.gitattributes` from the worktree or index.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
/// `--attr-source` appeared in git 2.40; an older git cannot be told to ignore attributes.
const MIN_GIT_VERSION: (u32, u32) = (2, 40);

fn git_supports_attr_source(cwd: &Path) -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let mut cmd = editxr_core::git::readonly_git_command(cwd);
        cmd.arg("--version");
        let Ok(out) =
            editxr_core::git::run_bounded(&mut cmd, 4096, Instant::now() + QUERY_DEADLINE)
        else {
            return false;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let mut parts = text
            .split_whitespace()
            .nth(2)
            .unwrap_or_default()
            .split('.')
            .map(|part| part.parse::<u32>().unwrap_or(0));
        let version = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        out.success && version >= MIN_GIT_VERSION
    })
}

/// True when `info/attributes` of either git dir holds any rule (or cannot be read as a regular file).
/// `--attr-source` does not silence that file, so a non-empty one fails the query closed.
fn info_attributes_present(dirs: [&Path; 2]) -> bool {
    dirs.iter().any(
        |dir| match editxr_core::git::read_regular_text(dir.join("info/attributes")) {
            Ok(text) => text
                .lines()
                .any(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#')),
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        },
    )
}

/// One local, literal-path index query on the existing coalesced worker.
/// A stalled child retains that worker's sole slot; the UI defers at DEADLINE.
/// Output memory is capped and query errors do not become guessed clean state.
pub(crate) fn query_index_status(path: &Path) -> Result<&'static str, ()> {
    query_index_status_within(path, QUERY_DEADLINE)
}

/// As [`query_index_status`] with an explicit per-child budget.
///
/// No attribute can select a filter or textconv driver: the child reads no worktree or index
/// `.gitattributes` (`--attr-source` on the empty tree), no attributes file, and a non-empty
/// `info/attributes` fails the query closed (`AUD-GIT-01`). The config probe is only a tripwire.
pub(crate) fn query_index_status_within(path: &Path, budget: Duration) -> Result<&'static str, ()> {
    let path = path.canonicalize().map_err(|_| ())?;
    if !path.is_file() {
        return Err(());
    }
    let discovery = editxr_core::git::discover_git(&path).ok_or(())?;
    let relative = path
        .strip_prefix(&discovery.worktree_root)
        .map_err(|_| ())?
        .components()
        .map(|part| part.as_os_str().to_str().ok_or(()))
        .collect::<Result<Vec<_>, _>>()?
        .join("/");
    if !git_supports_attr_source(&discovery.worktree_root)
        || info_attributes_present([&discovery.git_dir, &discovery.common_git_dir])
    {
        return Err(());
    }
    // A4: an include would make git open whatever it names (a device, a FIFO): refuse it up front.
    if !editxr_core::git::repo_config_has_includes(&discovery.worktree_root, budget).is_absent() {
        return Err(());
    }
    // Tripwire: an unreadable, oversized or stalled repository configuration fails closed.
    let mut probe = editxr_core::git::readonly_git_command(&discovery.worktree_root);
    probe.args(["config", "--includes", "--name-only", "--list"]);
    let probed =
        editxr_core::git::run_bounded(&mut probe, CONFIG_PROBE_BYTES, Instant::now() + budget)
            .map_err(|_| ())?;
    if !probed.success {
        return Err(());
    }
    let mut status = editxr_core::git::readonly_git_command(&discovery.worktree_root);
    status
        .args([
            "--literal-pathspecs",
            &format!("--attr-source={EMPTY_TREE}"),
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.untrackedCache=false",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignored=matching",
            "--ignore-submodules=all",
            "--no-renames",
            "--no-ahead-behind",
            "--",
        ])
        .arg(&relative);
    let out = editxr_core::git::run_bounded(&mut status, MAX_INDEX_BYTES, Instant::now() + budget)
        .map_err(|_| ())?;
    if !out.success {
        return Err(());
    }
    parse_index_status(&out.stdout, &relative)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Update {
    Unchanged,
    Replace(Option<String>),
}

struct Pending {
    path: PathBuf,
    generation: u64,
    started: Instant,
    deferred: bool,
}

struct Completion {
    status: Result<Option<String>, ()>,
    completed_at: Instant,
}

pub(crate) struct GitRefresh {
    query: Arc<Mutex<Query>>,
    jobs: SyncSender<PathBuf>,
    results: Receiver<Completion>,
    pending: Option<Pending>,
    next_poll: Instant,
    available: bool,
    disconnect_restarts: u8,
}

impl GitRefresh {
    pub(crate) fn spawn(
        query: impl Fn(&Path) -> Result<Option<String>, ()> + Send + 'static,
    ) -> Self {
        let query = Arc::new(Mutex::new(Box::new(query) as Query));
        let (jobs, results, available) = Self::start_worker(Arc::clone(&query));
        Self {
            query,
            jobs,
            results,
            pending: None,
            next_poll: Instant::now() + INTERVAL,
            available,
            disconnect_restarts: DISCONNECT_RESTARTS,
        }
    }

    fn start_worker(query: Arc<Mutex<Query>>) -> (SyncSender<PathBuf>, Receiver<Completion>, bool) {
        let (jobs, requests) = mpsc::sync_channel::<PathBuf>(1);
        let (done, results) = mpsc::sync_channel(1);
        // Dropping the handle deliberately detaches this sole reader. Dropping
        // the editor disconnects both channels, so it exits when IO returns.
        let worker = std::thread::Builder::new()
            .name("editxr-git-refresh".into())
            .spawn(move || {
                for path in requests {
                    let status = query
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)(
                        &path
                    );
                    let failed = status.is_err();
                    if done
                        .send(Completion {
                            status,
                            completed_at: Instant::now(),
                        })
                        .is_err()
                    {
                        break;
                    }
                    if failed {
                        break;
                    }
                }
            });
        (jobs, results, worker.is_ok())
    }

    fn restart_worker(&mut self, now: Instant) {
        let (jobs, results, available) = Self::start_worker(Arc::clone(&self.query));
        self.jobs = jobs;
        self.results = results;
        self.available = available;
        self.next_poll = now + INTERVAL;
        self.disconnect_restarts = self.disconnect_restarts.saturating_sub(1);
    }

    pub(crate) fn awaiting_result(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| !pending.deferred)
    }

    /// A verified save is a fresh opportunity to resume bounded Git polling.
    pub(crate) fn rearm_after_verified_save(&mut self, now: Instant) {
        self.disconnect_restarts = DISCONNECT_RESTARTS;
        self.next_poll = now;
    }

    #[cfg(test)]
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(test)]
    pub(crate) fn pending_generation(&self) -> Option<u64> {
        self.pending.as_ref().map(|pending| pending.generation)
    }

    #[cfg(test)]
    pub(crate) fn is_available(&self) -> bool {
        self.available
    }

    /// Starts one open-time inspection on this instance's worker and waits up to [`DEADLINE`].
    /// If the worker does not finish within [`DEADLINE`], the in-flight request is marked deferred
    /// and retained in `self.pending` so subsequent [`Self::tick`] calls observe that same
    /// completion without resubmitting.
    #[cfg(test)]
    pub(crate) fn start_open_inspection(
        &mut self,
        now: Instant,
        path: &Path,
        generation: u64,
        simulated_elapsed: Option<Duration>,
    ) -> Update {
        if self.pending.is_some() || !self.available {
            return Update::Unchanged;
        }
        match self.jobs.try_send(path.to_path_buf()) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Update::Unchanged,
            Err(TrySendError::Disconnected(_)) => {
                self.available = false;
                self.next_poll = now + INTERVAL;
                return Update::Unchanged;
            }
        }
        self.next_poll = now + INTERVAL;
        if let Some(elapsed) = simulated_elapsed {
            if elapsed >= DEADLINE {
                self.pending = Some(Pending {
                    path: path.to_path_buf(),
                    generation,
                    started: now.checked_sub(elapsed).unwrap_or(now),
                    deferred: true,
                });
                return Update::Unchanged;
            }
            if let Ok(completion) = self.results.recv_timeout(QUERY_DEADLINE) {
                if completion.status.is_ok() {
                    self.disconnect_restarts = DISCONNECT_RESTARTS;
                }
                self.next_poll = now + elapsed + INTERVAL;
                if let Ok(status) = completion.status {
                    return Update::Replace(status);
                }
                self.available = false;
                self.next_poll = now + INTERVAL;
                return Update::Unchanged;
            }
            self.available = false;
            return Update::Unchanged;
        }
        self.pending = Some(Pending {
            path: path.to_path_buf(),
            generation,
            started: now,
            deferred: false,
        });
        match self.results.recv_timeout(DEADLINE) {
            Ok(completion) => {
                self.pending = None;
                if completion.status.is_ok() {
                    self.disconnect_restarts = DISCONNECT_RESTARTS;
                }
                self.next_poll = completion.completed_at + INTERVAL;
                if let Ok(status) = completion.status {
                    return Update::Replace(status);
                }
                self.available = false;
                self.next_poll = now + INTERVAL;
                Update::Unchanged
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(pending) = self.pending.as_mut() {
                    pending.deferred = true;
                }
                Update::Unchanged
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.pending = None;
                self.available = false;
                Update::Unchanged
            }
        }
    }

    /// Replace changes advisory text; Unchanged preserves its current owner.
    pub(crate) fn tick(&mut self, now: Instant, path: &Path, generation: u64) -> Update {
        match self.results.try_recv() {
            Ok(completion) => {
                let Some(pending) = self.pending.take() else {
                    return Update::Unchanged;
                };
                if completion.status.is_ok() {
                    self.disconnect_restarts = DISCONNECT_RESTARTS;
                }
                if pending.path != path || pending.generation != generation {
                    self.next_poll = now + INTERVAL;
                    return Update::Unchanged;
                }
                let completed_within_budget = completion
                    .completed_at
                    .saturating_duration_since(pending.started)
                    < DEADLINE;
                self.next_poll = if completed_within_budget {
                    completion.completed_at + INTERVAL
                } else {
                    now + INTERVAL
                };
                if let Ok(status) = completion.status {
                    return Update::Replace(status);
                }
                self.available = false;
                self.next_poll = now + INTERVAL;
                return Update::Unchanged;
            }
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                if now >= self.next_poll && self.disconnect_restarts > 0 {
                    self.restart_worker(now);
                } else {
                    self.available = false;
                }
                return Update::Unchanged;
            }
            Err(TryRecvError::Empty) => {}
        }
        if let Some(pending) = self.pending.as_mut() {
            if !pending.deferred && now.saturating_duration_since(pending.started) >= DEADLINE {
                pending.deferred = true;
                return Update::Unchanged;
            }
            return Update::Unchanged;
        }
        if !self.available {
            if now < self.next_poll || self.disconnect_restarts == 0 {
                return Update::Unchanged;
            }
            self.restart_worker(now);
            if !self.available {
                return Update::Unchanged;
            }
        }
        if now < self.next_poll {
            return Update::Unchanged;
        }
        match self.jobs.try_send(path.to_path_buf()) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Update::Unchanged,
            Err(TrySendError::Disconnected(_)) => {
                self.available = false;
                self.next_poll = now + INTERVAL;
                return Update::Unchanged;
            }
        }
        self.next_poll = now + INTERVAL;
        self.pending = Some(Pending {
            path: path.to_path_buf(),
            generation,
            started: now,
            deferred: false,
        });
        Update::Unchanged
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    // traceability: F-016-UBI-02 - parse both porcelain columns and refuse malformed, foreign or multiple records.
    // mutant: treat the worktree column as always clean, or ignore the returned path.
    #[test]
    fn git_index_status_parser_reads_both_columns_and_refuses_unknown_records() {
        assert_eq!(parse_index_status(b"", "doc.md"), Ok("clean"));
        for (xy, expected) in [
            ("M ", "staged"),
            ("A ", "staged"),
            (" M", "unstaged"),
            (" D", "unstaged"),
            ("MM", "staged+unstaged"),
            ("AM", "staged+unstaged"),
            ("??", "untracked"),
            ("!!", "ignored"),
            ("UU", "conflict"),
            ("AA", "conflict"),
        ] {
            let record = format!("{xy} doc.md\0");
            assert_eq!(
                parse_index_status(record.as_bytes(), "doc.md"),
                Ok(expected),
                "{xy}"
            );
        }
        for bad in [
            b" M doc.md".as_slice(),
            b" M other.md\0",
            b" M doc.md\0?? other.md\0",
            b"ZZ doc.md\0",
            b"  doc.md\0",
            b"   doc.md\0",
            b"?",
            b" M\tdoc.md\0",
        ] {
            assert_eq!(parse_index_status(bad, "doc.md"), Err(()), "{bad:?}");
        }
    }

    // traceability: F-016-UNW-01 - stdout is accepted at the byte cap and refused at cap+1.
    // mutant: omit the porcelain output cap.
    #[test]
    fn git_index_status_parser_bounds_stdout_at_cap_and_cap_plus_one() {
        let relative = "p".repeat(MAX_INDEX_BYTES - 4);
        let record = format!(" M {relative}\0");
        assert_eq!(record.len(), MAX_INDEX_BYTES);
        assert_eq!(
            parse_index_status(record.as_bytes(), &relative),
            Ok("unstaged")
        );
        let longer = relative + "p";
        let record = format!(" M {longer}\0");
        assert_eq!(record.len(), MAX_INDEX_BYTES + 1);
        assert_eq!(parse_index_status(record.as_bytes(), &longer), Err(()));
    }

    fn controlled(now: Instant) -> (GitRefresh, Receiver<PathBuf>, SyncSender<Completion>) {
        let (jobs, requests) = mpsc::sync_channel(1);
        let (done, results) = mpsc::sync_channel(1);
        (
            GitRefresh {
                query: Arc::new(Mutex::new(Box::new(|_| Ok(Some("recovered".into()))))),
                jobs,
                results,
                pending: None,
                next_poll: now + INTERVAL,
                available: true,
                disconnect_restarts: DISCONNECT_RESTARTS,
            },
            requests,
            done,
        )
    }

    // traceability: F-016-EVT-01 - one outstanding periodic read defers at its deadline without queueing more work.
    #[test]
    fn git_refresh_bounds_busy_worker_and_defers_at_deadline() {
        let now = Instant::now();
        let path = Path::new("fixture.md");
        let (mut refresh, jobs, done) = controlled(now);
        assert_eq!(
            refresh.tick(
                (now + INTERVAL)
                    .checked_sub(Duration::from_nanos(1))
                    .unwrap(),
                path,
                1
            ),
            Update::Unchanged
        );
        assert!(jobs.try_recv().is_err());
        assert_eq!(refresh.tick(now + INTERVAL, path, 1), Update::Unchanged);
        assert_eq!(jobs.try_recv().unwrap(), path);
        let start = now + INTERVAL;
        assert_eq!(
            refresh.tick(
                (start + DEADLINE)
                    .checked_sub(Duration::from_nanos(1))
                    .unwrap(),
                path,
                1
            ),
            Update::Unchanged
        );
        assert!(
            refresh.awaiting_result(),
            "the read is on time one nanosecond before the deadline"
        );
        assert_eq!(refresh.tick(start + DEADLINE, path, 1), Update::Unchanged);
        assert!(
            !refresh.awaiting_result(),
            "the read is deferred at the exact deadline"
        );
        assert_eq!(
            refresh.tick(start + DEADLINE + Duration::from_nanos(1), path, 1),
            Update::Unchanged
        );
        assert!(
            !refresh.awaiting_result(),
            "a deferred read remains deferred after the deadline"
        );
        for n in 1..=100 {
            assert_eq!(
                refresh.tick(start + Duration::from_secs(n), path, 1),
                Update::Unchanged
            );
            assert!(
                jobs.try_recv().is_err(),
                "stalled query queued another read"
            );
        }
        // A completion stamped at the exact deadline is accepted when the UI
        // drains later, but it uses drain time for the following poll.
        let (mut queued, queued_jobs, queued_done) = controlled(now);
        queued.tick(start, path, 1);
        queued_jobs.try_recv().unwrap();
        queued_done
            .send(Completion {
                status: Ok(Some("late".into())),
                completed_at: start + DEADLINE,
            })
            .unwrap();
        assert_eq!(
            queued.tick(start + DEADLINE + Duration::from_millis(50), path, 1),
            Update::Replace(Some("late".into()))
        );
        assert_eq!(
            queued.next_poll,
            start + DEADLINE + Duration::from_millis(50) + INTERVAL
        );
        done.send(Completion {
            status: Ok(Some("late".into())),
            completed_at: start + Duration::from_secs(101),
        })
        .unwrap();
        let finished = start + Duration::from_secs(101);
        assert_eq!(
            refresh.tick(finished, path, 1),
            Update::Replace(Some("late".into())),
            "a completed current read must restore the current context"
        );
        assert!(jobs.try_recv().is_err());
        refresh.tick(
            (finished + INTERVAL)
                .checked_sub(Duration::from_nanos(1))
                .unwrap(),
            path,
            1,
        );
        assert!(jobs.try_recv().is_err());
        refresh.tick(finished + INTERVAL, path, 1);
        assert_eq!(jobs.try_recv().unwrap(), path);
    }

    // traceability: F-016-EVT-01 - UI scheduling delay does not misclassify a promptly completed Git read as stalled.
    #[test]
    fn git_refresh_schedules_next_poll_from_worker_completion_time() {
        let now = Instant::now();
        let start = now + INTERVAL;
        let path = Path::new("fixture.md");
        let (mut refresh, jobs, done) = controlled(now);
        refresh.tick(start, path, 1);
        jobs.try_recv().unwrap();
        done.send(Completion {
            status: Ok(Some("fresh".into())),
            completed_at: start + Duration::from_millis(5),
        })
        .unwrap();

        assert_eq!(
            refresh.tick(start + Duration::from_millis(150), path, 1),
            Update::Replace(Some("fresh".into()))
        );
        assert_eq!(
            refresh.next_poll,
            start + Duration::from_millis(5) + INTERVAL
        );
    }

    // traceability: F-016-EVT-01 - a slow periodic reader eventually restores its current result without extra readers.
    #[test]
    fn git_refresh_accepts_result_after_deferral() {
        let now = Instant::now();
        let start = now + INTERVAL;
        let path = Path::new("fixture.md");
        let (mut refresh, jobs, done) = controlled(now);
        refresh.tick(start, path, 1);
        jobs.try_recv().unwrap();
        assert_eq!(refresh.tick(start + DEADLINE, path, 1), Update::Unchanged);
        done.send(Completion {
            status: Ok(Some("eventually fresh".into())),
            completed_at: start + DEADLINE + Duration::from_millis(50),
        })
        .unwrap();

        assert_eq!(
            refresh.tick(start + DEADLINE + Duration::from_millis(60), path, 1),
            Update::Replace(Some("eventually fresh".into()))
        );
        assert!(jobs.try_recv().is_err());
    }

    // traceability: F-016-EVT-01 - a failed metadata read gets one recovery attempt and then stops retrying.
    #[test]
    fn git_refresh_bounds_repeated_worker_failures_without_clearing_context() {
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_for_query = std::sync::Arc::clone(&attempts);
        let mut refresh = GitRefresh::spawn(move |_| {
            attempts_for_query.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(())
        });
        let path = Path::new("fixture.md");
        let start = Instant::now() + INTERVAL;
        refresh.tick(start, path, 1);
        let first_deadline = Instant::now() + Duration::from_secs(2);
        while refresh.pending.is_some() {
            assert_eq!(refresh.tick(Instant::now(), path, 1), Update::Unchanged);
            assert!(
                Instant::now() < first_deadline,
                "failed reader remained pending"
            );
            std::thread::yield_now();
        }
        assert!(
            !refresh.available,
            "a failed query must retain, not replace, status"
        );
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
        let retry = refresh.next_poll;
        assert_eq!(refresh.tick(retry, path, 1), Update::Unchanged);
        assert!(refresh.available);
        let retry = refresh.next_poll;
        assert_eq!(refresh.tick(retry, path, 1), Update::Unchanged);
        let retry_deadline = Instant::now() + Duration::from_secs(2);
        while refresh.pending.is_some() {
            assert_eq!(refresh.tick(Instant::now(), path, 1), Update::Unchanged);
            assert!(
                Instant::now() < retry_deadline,
                "recovery read remained pending"
            );
            std::thread::yield_now();
        }
        assert!(!refresh.available);
        let exhausted = refresh.next_poll;
        refresh.tick(exhausted, path, 1);
        assert!(
            !refresh.available,
            "repeated failures must exhaust the restart budget"
        );
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);

        refresh.rearm_after_verified_save(Instant::now());
        let save_retry_deadline = Instant::now() + Duration::from_secs(2);
        while refresh.available || attempts.load(std::sync::atomic::Ordering::SeqCst) < 3 {
            let now = Instant::now().max(refresh.next_poll);
            refresh.tick(now, path, 1);
            assert!(
                Instant::now() < save_retry_deadline,
                "verified-save recovery read remained pending"
            );
            std::thread::yield_now();
        }
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert!(!refresh.available);
    }

    // traceability: F-016-UBI-02 - completed context is accepted only for its captured path and save generation.
    #[test]
    fn git_refresh_rejects_stale_path_and_save_generation() {
        let now = Instant::now();
        for (path, generation, expected) in [
            ("other.md", 1, Update::Unchanged),
            ("fixture.md", 2, Update::Unchanged),
            ("fixture.md", 1, Update::Replace(Some("fresh".to_string()))),
        ] {
            let (mut refresh, jobs, done) = controlled(now);
            refresh.tick(now + INTERVAL, Path::new("fixture.md"), 1);
            assert_eq!(jobs.try_recv().unwrap(), Path::new("fixture.md"));
            done.send(Completion {
                status: Ok(Some("fresh".into())),
                completed_at: now + INTERVAL + Duration::from_millis(1),
            })
            .unwrap();
            assert_eq!(
                refresh.tick(
                    now + INTERVAL + Duration::from_millis(1),
                    Path::new(path),
                    generation
                ),
                expected
            );
        }
    }

    // traceability: F-016-UBI-02 - a successful stale read resets the bounded worker recovery budget.
    #[test]
    fn git_refresh_successful_stale_result_resets_failure_budget() {
        let now = Instant::now();
        let start = now + INTERVAL;
        let path = Path::new("fixture.md");
        let (mut refresh, jobs, done) = controlled(now);
        refresh.disconnect_restarts = 0;
        refresh.tick(start, path, 1);
        assert_eq!(jobs.try_recv().unwrap(), path);
        done.send(Completion {
            status: Ok(Some("fresh but stale".into())),
            completed_at: start + Duration::from_millis(1),
        })
        .unwrap();

        assert_eq!(
            refresh.tick(start + Duration::from_millis(2), Path::new("renamed.md"), 1),
            Update::Unchanged
        );
        drop(done);
        drop(jobs);
        refresh.tick(start + Duration::from_secs(2), Path::new("renamed.md"), 1);
        assert!(
            refresh.available,
            "a successful stale read proves the worker recovered and permits its one bounded restart"
        );
    }

    // traceability: F-016-UNW-01 - a blocked metadata reader cannot hold tick or editor destruction.
    #[test]
    fn git_refresh_worker_defers_io_and_detaches_on_drop() {
        let (entered, started) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel::<()>(1);
        let mut refresh = GitRefresh::spawn(move |_| {
            entered.send(()).unwrap();
            let _ = gate.recv();
            Ok(Some("done".into()))
        });
        let (returned, observed) = mpsc::sync_channel(1);
        let driver = std::thread::spawn(move || {
            refresh.tick(Instant::now() + INTERVAL, Path::new("fixture.md"), 1);
            drop(refresh);
            let _ = returned.send(());
        });
        let entered = started.recv_timeout(Duration::from_secs(2)).is_ok();
        let detached = observed.recv_timeout(Duration::from_secs(1)).is_ok();
        drop(release); // release even a regressed joining worker before assertions
        driver.join().unwrap();
        assert!(entered, "worker never received its query");
        assert!(detached, "tick or drop waited for filesystem IO");
    }
}
