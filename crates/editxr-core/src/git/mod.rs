//! `editxr-git`
//!
//! Git/worktree status adapter (spec §18). Failures are non-fatal (spec §28).
//!
//! Implements local repository and worktree status detection without blocking
//! editing or requiring network access (F-016).
//! Dependency direction is enforced by `scripts/check_dependency_direction.py`.

pub mod blame;
pub mod diff;
pub mod discovery;
pub mod head;
pub mod upstream;
pub mod worktree;

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use crate::state::{FileGitStatus, GitHead, GitState, UpstreamStatus};
pub use blame::{
    parse_porcelain_blame, parse_porcelain_blame_checked, run_bounded, BlameParseError,
    BlameProvider, BlameRequest, BlameTooltip, BlameUnavailable, BoundedOutput,
    LocalGitBlameProvider, BLAME_DEADLINE, BLAME_FIELD_CHARS, BLAME_OUTPUT_CAP,
};
pub use diff::{
    compute_gutter_diff, compute_gutter_diff_checked, format_readonly_head_diff, parse_and_diff,
    parse_and_diff_checked, within_diff_bounds, DiffLimitExceeded, GutterDiffMarker, LineDiffState,
    MAX_DIFF_LCS_CELLS, MAX_DIFF_LINES_PER_SIDE,
};
pub use discovery::{discover_git, GitDiscovery};
pub use head::parse_head;
pub use upstream::parse_upstream;
pub use worktree::{derive_workspace_id, WorktreeInfo};

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-git";

/// Maximum committed `HEAD` blob size (`4 MiB`) loaded for gutter/diff comparison (`R935-GIT-06`).
pub const MAX_HEAD_BLOB_BYTES: usize = 4_194_304;

/// A committed `HEAD` blob baseline explicitly bound to `(resolved_path, head_oid)` (`R935-GIT-01`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadBaseline {
    /// Canonical path of the document this baseline was resolved for.
    pub resolved_path: PathBuf,
    /// Worktree-relative slash-normalized path queried in `HEAD`.
    pub relative_path: String,
    /// Full resolved commit OID of `HEAD`.
    pub head_oid: String,
    /// UTF-8 content of the committed `HEAD` blob.
    pub content: String,
}

/// Outcome of resolving a document path against the local repository's `HEAD` tree (`R935-GIT-01`, `R935-GIT-06`, `R935-GIT-07`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadBaselineOutcome {
    /// Path is tracked in `HEAD` with a UTF-8 blob within [`MAX_HEAD_BLOB_BYTES`].
    Bound(HeadBaseline),
    /// Path is outside any Git repository.
    NoRepository,
    /// Repository has an unborn `HEAD` or unreadable `HEAD` ref.
    UnbornHead {
        /// Canonical path of the document.
        resolved_path: PathBuf,
    },
    /// Path is inside a repository with a valid `HEAD`, but not present in `HEAD`.
    Untracked {
        /// Canonical path of the document.
        resolved_path: PathBuf,
        /// Full resolved commit OID of `HEAD`.
        head_oid: String,
    },
    /// Path's `HEAD` blob exceeds [`MAX_HEAD_BLOB_BYTES`].
    Oversized {
        /// Canonical path of the document.
        resolved_path: PathBuf,
        /// Full resolved commit OID of `HEAD`.
        head_oid: String,
        /// Reported size of the `HEAD` blob in bytes.
        blob_bytes: usize,
    },
    /// Path's `HEAD` blob is non-UTF-8 binary data.
    Binary {
        /// Canonical path of the document.
        resolved_path: PathBuf,
        /// Full resolved commit OID of `HEAD`.
        head_oid: String,
    },
    /// Corrupt Git metadata or local object read failure.
    MetadataError {
        /// Canonical path of the document.
        resolved_path: PathBuf,
        /// Diagnostic reason.
        reason: String,
    },
}

/// Deterministic provider trait for loading a document's `HEAD` baseline (`R935-GIT-01`, STE notes).
pub trait HeadBaselineProvider: Send + Sync {
    /// Resolve `resolved_path` against local Git discovery and load the committed `HEAD` baseline.
    fn load_head_baseline(&self, resolved_path: &Path) -> HeadBaselineOutcome;
}

/// Production read-only local Git object provider (`R935-GIT-01`).
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalGitHeadProvider;

impl HeadBaselineProvider for LocalGitHeadProvider {
    fn load_head_baseline(&self, resolved_path: &Path) -> HeadBaselineOutcome {
        load_head_baseline(resolved_path)
    }
}

/// Spawns a read-only local `git` command with scrubbed environment and no locks (`R935-GIT-01`, `R935-GIT-07`).
/// Every spawn carries a wall-clock deadline; on expiry the exact child is killed and reaped and the
/// call reports `TimedOut`, so the caller marks the baseline unavailable (`AUD-GIT-03`).
fn run_git_readonly(
    worktree_root: &Path,
    args: &[&str],
    budget: Duration,
) -> std::io::Result<BoundedOutput> {
    let mut cmd = readonly_git_command(worktree_root);
    cmd.args(args);
    run_bounded(
        &mut cmd,
        MAX_HEAD_BLOB_BYTES + GIT_STDERR_ALLOWANCE,
        std::time::Instant::now() + budget,
    )
    .map_err(|why| {
        if matches!(why, BlameUnavailable::Timeout) {
            std::io::Error::new(std::io::ErrorKind::TimedOut, GIT_READ_TIMED_OUT)
        } else {
            std::io::Error::other(format!("local git read unavailable: {why:?}"))
        }
    })
}

/// Wall-clock budget for each single `git` child of a HEAD baseline load (`AUD-GIT-03`).
pub const GIT_SPAWN_DEADLINE: Duration = Duration::from_secs(5);
/// Reason carried by a `MetadataError` baseline when a git child hit its deadline (`AUD-GIT-03`).
pub const GIT_READ_TIMED_OUT: &str = "local git read timed out";
const GIT_STDERR_ALLOWANCE: usize = 64 * 1024;
/// Reason carried by a `MetadataError` baseline when the repository config holds an include (`A4b`).
pub const REPO_CONFIG_INCLUDES: &str = "repository config includes";

/// Builds the fixed read-only `git` invocation prefix (scrubbed environment, disabled
/// locks/replacements/lazy fetch/network/helpers) without a subcommand, so callers choose
/// their own execution lifecycle (`R935-GIT-01`, `R935-GIT-07`, `R935-GIT2-06`).
#[must_use]
pub fn readonly_git_command(worktree_root: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(git_program());
    cmd.current_dir(worktree_root)
        .stdin(std::process::Stdio::null());
    for (key, _) in std::env::vars_os() {
        if let Some(name) = key.to_str() {
            let upper = name.to_ascii_uppercase();
            if upper.starts_with("GIT_")
                || upper.starts_with("SSH_")
                || matches!(
                    upper.as_str(),
                    "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY"
                )
            {
                cmd.env_remove(&key);
            }
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("GIT_PAGER", "cat")
        .env("GCM_INTERACTIVE", "never")
        .args([
            "--no-pager",
            "--no-optional-locks",
            "--no-replace-objects",
            "--no-lazy-fetch",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.sshCommand=false",
            "-c",
            "core.gitProxy=none",
            "-c",
            "core.askPass=",
            "-c",
            "core.pager=cat",
            "-c",
            "core.editor=false",
            "-c",
            "core.quotepath=false",
            "-c",
            "credential.helper=",
            "-c",
            "diff.external=",
            "-c",
            "filter.lfs.clean=",
            "-c",
            "filter.lfs.smudge=",
            "-c",
            "filter.lfs.process=",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.file.allow=never",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "protocol.git.allow=never",
            "-c",
            "protocol.ssh.allow=never",
            "-c",
            "protocol.http.allow=never",
            "-c",
            "protocol.https.allow=never",
            "-c",
            "protocol.ftp.allow=never",
            "-c",
            "protocol.ftps.allow=never",
            "-c",
            "protocol.rsync.allow=never",
        ]);
    cmd
}

/// Result of the repository include probe (`GD1-01`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncludeProbe {
    /// The repository config holds an `include.path` or `includeIf.*` entry.
    Present,
    /// The probe ran and found no include.
    Absent,
    /// The probe hit its deadline and was killed; carries the time it ran.
    TimedOut(Duration),
    /// The probe could not run to a verdict; carries the elapsed time and a bounded, escaped stderr excerpt.
    Failed(Duration, String),
}

/// Longest stderr excerpt carried by [`IncludeProbe::Failed`] (`GD1-04`).
const INCLUDE_PROBE_STDERR_EXCERPT: usize = 200;

impl IncludeProbe {
    /// True only when the probe positively found no include; every other outcome refuses the read (`GD1-03`).
    #[must_use]
    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    /// Diagnostic reason naming the outcome (`GD1-02`). A timeout leads with [`GIT_READ_TIMED_OUT`] so
    /// callers keying on the stall reason still match. `Absent` has no refusal reason.
    #[must_use]
    pub fn refusal_reason(&self) -> String {
        match self {
            Self::Present | Self::Absent => REPO_CONFIG_INCLUDES.to_owned(),
            Self::TimedOut(elapsed) => format!(
                "{GIT_READ_TIMED_OUT}: include probe timed out after {} ms",
                elapsed.as_millis()
            ),
            Self::Failed(_, stderr) => format!("include probe failed: {stderr}"),
        }
    }
}

/// Bounds `bytes` and escapes control and bidi formatting characters (`GD1-04`, HBD-01).
fn bounded_escaped_excerpt(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    for ch in text.chars() {
        let piece: String = if ch.is_control()
            || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            ch.escape_default().to_string()
        } else {
            ch.to_string()
        };
        if out.len() + piece.len() > INCLUDE_PROBE_STDERR_EXCERPT {
            break;
        }
        out.push_str(&piece);
    }
    out
}

fn object_error_excerpt(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "local git object unavailable".to_owned()
    } else {
        bounded_escaped_excerpt(trimmed.as_bytes())
    }
}

/// Classifies one run of an include-probe command (`GD1-01`). Split from [`repo_config_has_includes`] so a
/// test can inject a hanging or missing command.
fn classify_include_probe(cmd: &mut std::process::Command, budget: Duration) -> IncludeProbe {
    let started = std::time::Instant::now();
    match run_bounded(cmd, 64 * 1024, started + budget) {
        Ok(out) if out.success => {
            if out.stdout.is_empty() {
                IncludeProbe::Absent
            } else {
                IncludeProbe::Present
            }
        }
        // git config exits 1 with no output when nothing matches; any other failure is an error.
        Ok(out) if out.stdout.is_empty() && out.stderr.is_empty() => IncludeProbe::Absent,
        Ok(out) => IncludeProbe::Failed(started.elapsed(), bounded_escaped_excerpt(&out.stderr)),
        Err(BlameUnavailable::Timeout) => IncludeProbe::TimedOut(started.elapsed()),
        Err(why) => IncludeProbe::Failed(started.elapsed(), format!("{why:?}")),
    }
}

/// Probes whether the repository's own configuration (local and worktree scope, never following includes)
/// holds any `include.path` or `includeIf.*` entry. Git follows an include by opening whatever it names,
/// including a device or FIFO, so callers fail closed on anything but [`IncludeProbe::Absent`].
#[must_use]
pub fn repo_config_has_includes(worktree_root: &Path, budget: Duration) -> IncludeProbe {
    let mut cmd = readonly_git_command(worktree_root);
    cmd.args([
        "config",
        "--no-includes",
        "--name-only",
        "--get-regexp",
        "^include(if)?\\.",
    ]);
    classify_include_probe(&mut cmd, budget)
}

/// Largest metadata file the git module reads (config, packed-refs, HEAD, rebase state).
pub const MAX_METADATA_BYTES: u64 = 16 * 1024 * 1024;

/// `O_NONBLOCK` for the supported unix targets (no `libc` dependency in this crate).
#[cfg(target_os = "macos")]
const O_NONBLOCK: i32 = 0x0004;
#[cfg(target_os = "linux")]
const O_NONBLOCK: i32 = 0x0800;

/// Reads a repository-controlled text file only when it is a regular file: opened `O_NONBLOCK` so a FIFO
/// cannot block the open, checked with `fstat`, and read through a size cap (`AUD-GIT-05`, `A5`).
///
/// # Errors
/// Returns an error for a missing, non-regular, oversized or non-UTF-8 file.
pub fn read_regular_text(path: impl AsRef<Path>) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(O_NONBLOCK);
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    if !std::fs::metadata(path.as_ref())?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let file = options.open(path.as_ref())?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut text = String::new();
    file.take(MAX_METADATA_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_METADATA_BYTES {
        return Err(std::io::Error::other("metadata file too large"));
    }
    Ok(text)
}

/// Absolute path of the `git` executable, resolved once from absolute `PATH` entries only so an empty or
/// relative entry can never select a repository's own `./git` (`A6`).
fn git_program() -> &'static Path {
    static GIT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    GIT.get_or_init(|| {
        let found = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("git"))
                .find(|candidate| candidate.is_file())
        });
        found.unwrap_or_else(|| PathBuf::from("/usr/bin/git"))
    })
}

/// Resolves `path` against local Git discovery and loads its committed `HEAD` blob (`R935-GIT-01`).
#[must_use]
pub fn load_head_baseline(path: &Path) -> HeadBaselineOutcome {
    load_head_baseline_within(path, GIT_SPAWN_DEADLINE)
}

/// As [`load_head_baseline`] with an explicit per-child wall-clock budget (`AUD-GIT-03`).
#[must_use]
pub fn load_head_baseline_within(path: &Path, budget: Duration) -> HeadBaselineOutcome {
    let resolved_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let Some(discovery) = discover_git(&resolved_path).or_else(|| discover_git(path)) else {
        return HeadBaselineOutcome::NoRepository;
    };
    if !discovery.common_git_dir.join("objects").is_dir() {
        return HeadBaselineOutcome::NoRepository;
    }

    let head = parse_head(&discovery.git_dir);
    if matches!(head, GitHead::NoRepo) {
        return HeadBaselineOutcome::MetadataError {
            resolved_path,
            reason: "invalid or unreadable HEAD".to_owned(),
        };
    }

    let worktree_root = discovery
        .worktree_root
        .canonicalize()
        .unwrap_or_else(|_| discovery.worktree_root.clone());
    let Ok(rel) = resolved_path
        .strip_prefix(&worktree_root)
        .or_else(|_| path.strip_prefix(&discovery.worktree_root))
    else {
        return HeadBaselineOutcome::NoRepository;
    };
    let relative_path = rel
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(os) => os.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if relative_path.is_empty() {
        return HeadBaselineOutcome::NoRepository;
    }

    // A repository include makes every git child open whatever it names (a device, a FIFO): refuse
    // before any child that reads the config runs (`A4b`, ruling 1041).
    let include_probe = repo_config_has_includes(&worktree_root, budget);
    if !include_probe.is_absent() {
        return HeadBaselineOutcome::MetadataError {
            resolved_path,
            reason: include_probe.refusal_reason(),
        };
    }

    let rev_out = match run_git_readonly(
        &worktree_root,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        budget,
    ) {
        Ok(out) => out,
        Err(err) => {
            return HeadBaselineOutcome::MetadataError {
                resolved_path,
                reason: err.to_string(),
            };
        }
    };
    if !rev_out.success {
        return HeadBaselineOutcome::UnbornHead { resolved_path };
    }
    let head_oid = String::from_utf8_lossy(&rev_out.stdout).trim().to_owned();
    read_head_blob(
        &worktree_root,
        resolved_path,
        relative_path,
        head_oid,
        budget,
    )
}

fn read_head_blob(
    worktree_root: &Path,
    resolved_path: PathBuf,
    relative_path: String,
    head_oid: String,
    budget: Duration,
) -> HeadBaselineOutcome {
    let object_spec = format!("{head_oid}:{relative_path}");
    let size_out = match run_git_readonly(worktree_root, &["cat-file", "-s", &object_spec], budget)
    {
        Ok(out) => out,
        Err(err) => {
            return HeadBaselineOutcome::MetadataError {
                resolved_path,
                reason: err.to_string(),
            };
        }
    };
    if !size_out.success {
        let is_untracked = run_git_readonly(
            worktree_root,
            &[
                "ls-tree",
                "--full-tree",
                "-z",
                &head_oid,
                "--",
                &relative_path,
            ],
            budget,
        )
        .is_ok_and(|ls_out| ls_out.success && ls_out.stdout.is_empty());
        if is_untracked {
            return HeadBaselineOutcome::Untracked {
                resolved_path,
                head_oid,
            };
        }
        return HeadBaselineOutcome::MetadataError {
            resolved_path,
            reason: object_error_excerpt(&size_out.stderr),
        };
    }
    let Ok(blob_bytes) = String::from_utf8_lossy(&size_out.stdout)
        .trim()
        .parse::<usize>()
    else {
        return HeadBaselineOutcome::MetadataError {
            resolved_path,
            reason: "invalid HEAD blob size".to_owned(),
        };
    };
    if blob_bytes > MAX_HEAD_BLOB_BYTES {
        return HeadBaselineOutcome::Oversized {
            resolved_path,
            head_oid,
            blob_bytes,
        };
    }

    let blob_out =
        match run_git_readonly(worktree_root, &["cat-file", "blob", &object_spec], budget) {
            Ok(out) if out.success => out,
            Ok(out) => {
                return HeadBaselineOutcome::MetadataError {
                    resolved_path,
                    reason: object_error_excerpt(&out.stderr),
                };
            }
            Err(err) => {
                return HeadBaselineOutcome::MetadataError {
                    resolved_path,
                    reason: err.to_string(),
                };
            }
        };
    if blob_out.stdout.len() > MAX_HEAD_BLOB_BYTES {
        return HeadBaselineOutcome::Oversized {
            resolved_path,
            head_oid,
            blob_bytes: blob_out.stdout.len(),
        };
    }

    match String::from_utf8(blob_out.stdout) {
        Ok(content) => HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path,
            relative_path,
            head_oid,
            content,
        }),
        Err(_) => HeadBaselineOutcome::Binary {
            resolved_path,
            head_oid,
        },
    }
}

/// Errors encountered while querying Git status. All errors are non-fatal (spec §28).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitError {
    /// Not in a git repository.
    NoRepository,
    /// Git query timed out without stalling editor input latency (F-016-UNW-01).
    Timeout,
    /// IO error while reading git metadata.
    Io(String),
}

/// Inspects git status for an active document path.
///
/// Fulfills contract F-016:
/// - Inputs: Active path; Git metadata; Local refs.
/// - Preconditions: File may or may not be in Git repository.
/// - Outputs: `GitState`.
/// - Unknown/no-repo states are non-alarming (returns `GitState::default()`).
/// - Git errors never block editing.
#[must_use]
pub fn inspect_repository(path: &Path) -> GitState {
    let Some(discovery) = discover_git(path) else {
        return GitState::default();
    };

    let head = parse_head(&discovery.git_dir);
    let upstream = match &head {
        GitHead::Branch(branch) => parse_upstream(
            &discovery.common_git_dir,
            &discovery.git_dir,
            branch.as_str(),
        ),
        _ => UpstreamStatus::None,
    };

    let workspace_id =
        derive_workspace_id(&discovery.worktree_root, discovery.worktree_name.as_deref());

    let file_status = if !matches!(head, GitHead::NoRepo)
        && discovery.common_git_dir.join("objects").is_dir()
    {
        match load_head_baseline(path) {
            HeadBaselineOutcome::Bound(baseline) => match std::fs::read(path) {
                Ok(disk_bytes) if disk_bytes == baseline.content.as_bytes() => FileGitStatus::Clean,
                _ => FileGitStatus::Modified,
            },
            HeadBaselineOutcome::Oversized { .. } | HeadBaselineOutcome::Binary { .. } => {
                FileGitStatus::Modified
            }
            // Untracked and unborn HEAD are plain untracked files. R1051-408: when Git could not
            // compare the file with HEAD (no repository, metadata error) the answer is the same
            // documented non-alarming unknown state, never a verified-looking Clean.
            HeadBaselineOutcome::Untracked { .. }
            | HeadBaselineOutcome::UnbornHead { .. }
            | HeadBaselineOutcome::NoRepository
            | HeadBaselineOutcome::MetadataError { .. } => FileGitStatus::UntrackedOrNoRepo,
        }
    } else {
        // Unreadable HEAD or absent object storage: nothing can be verified (R1051-408).
        FileGitStatus::UntrackedOrNoRepo
    };

    GitState {
        repo_root: Some(discovery.repo_root),
        worktree_root: Some(discovery.worktree_root),
        worktree_name: discovery.worktree_name,
        is_linked_worktree: discovery.is_linked_worktree,
        head,
        upstream,
        file_status,
        workspace_id: Some(workspace_id),
    }
}

/// Inspects git status with an explicit timeout (F-016-UNW-01).
/// If the query times out or stalls, returns `Err(GitError::Timeout)` non-fatally.
///
/// # Errors
/// Returns `GitError::Timeout` if the inspection exceeds the duration.
pub fn inspect_repository_with_timeout(
    path: &Path,
    timeout: Duration,
) -> Result<GitState, GitError> {
    if timeout.is_zero() {
        return Err(GitError::Timeout);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let path_buf = path.to_path_buf();
    std::thread::spawn(move || {
        let state = inspect_repository(&path_buf);
        let _ = tx.send(state);
    });

    rx.recv_timeout(timeout).map_err(|_| GitError::Timeout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = crate::test_tmp::temp_dir().join(format!(
            "editxr-r935-git-core-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            let Ok(entries) = fs::read_dir(cur) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(base, &path, out);
                } else if let Ok(bytes) = fs::read(&path) {
                    if let Ok(rel) = path.strip_prefix(base) {
                        out.insert(rel.to_path_buf(), bytes);
                    }
                }
            }
        }
        let mut map = BTreeMap::new();
        walk(root, root, &mut map);
        map
    }

    fn run_git(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .args(args)
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} failed");
    }

    fn run_git_hermetic(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(repo)
            .arg("-c")
            .arg("maintenance.auto=false")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .status()
            .expect("spawn hermetic git");
        assert!(status.success(), "hermetic git {args:?} failed");
    }

    // traceability: untraced - R935-GIT-01, R935-GIT-04, R935-GIT-07 inspect_repository and load_head_baseline on tracked/modified/untracked files with zero .git mutation
    #[test]
    fn red_green_inspect_repository_reports_modified_and_untracked_against_head() {
        let root = temp_dir("inspect-modified");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        run_git_hermetic(&repo, &["init", "-b", "main"]);
        run_git_hermetic(&repo, &["config", "core.untrackedCache", "false"]);
        run_git_hermetic(&repo, &["config", "core.fsmonitor", "false"]);
        let tracked = repo.join("notes.md");
        fs::write(&tracked, "alpha\nbeta\ngamma\n").unwrap();
        run_git_hermetic(&repo, &["add", "notes.md"]);
        run_git_hermetic(&repo, &["commit", "-m", "initial"]);

        let git_before = snapshot_tree(&repo.join(".git"));
        let clean_state = inspect_repository(&tracked);
        assert_eq!(clean_state.file_status, FileGitStatus::Clean);

        // Modify working tree file without staging or committing
        fs::write(&tracked, "alpha\nbeta2\ngamma\n").unwrap();
        let modified_state = inspect_repository(&tracked);
        assert_eq!(
            modified_state.file_status,
            FileGitStatus::Modified,
            "modified tracked file must report FileGitStatus::Modified"
        );

        let outcome = load_head_baseline(&tracked);
        match &outcome {
            HeadBaselineOutcome::Bound(baseline) => {
                assert_eq!(baseline.content, "alpha\nbeta\ngamma\n");
                assert_eq!(baseline.relative_path, "notes.md");
                assert!(!baseline.head_oid.is_empty());
            }
            other => panic!("expected Bound baseline, got {other:?}"),
        }

        // Untracked file in the same repository must report UntrackedOrNoRepo
        let untracked = repo.join("scratch.md");
        fs::write(&untracked, "untracked\n").unwrap();
        let untracked_state = inspect_repository(&untracked);
        assert_eq!(
            untracked_state.file_status,
            FileGitStatus::UntrackedOrNoRepo
        );
        assert!(matches!(
            load_head_baseline(&untracked),
            HeadBaselineOutcome::Untracked { .. }
        ));

        let git_after = snapshot_tree(&repo.join(".git"));
        let changed_paths: BTreeSet<String> = git_before
            .keys()
            .chain(git_after.keys())
            .filter(|path| git_before.get(*path) != git_after.get(*path))
            .map(|path| path.display().to_string())
            .collect();
        assert_eq!(
            git_before, git_after,
            ".git directory must be byte-identical before and after read-only inspection; changed paths: {changed_paths:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    // traceability: untraced - R935-GIT-06, R935-GIT-07 MAX_HEAD_BLOB_BYTES boundary pair (4_194_304 vs 4_194_305) and unborn HEAD
    #[test]
    fn load_head_baseline_enforces_4mib_cap_and_handles_unborn_head() {
        let root = temp_dir("blob-cap-and-unborn");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]);

        // Unborn HEAD repository
        let doc = repo.join("blob.txt");
        fs::write(&doc, "initial\n").unwrap();
        assert!(matches!(
            load_head_baseline(&doc),
            HeadBaselineOutcome::UnbornHead { .. }
        ));
        assert_eq!(
            inspect_repository(&doc).file_status,
            FileGitStatus::UntrackedOrNoRepo
        );

        // Commit exact 4_194_304-byte blob -> Bound
        let exact_cap = vec![b'a'; MAX_HEAD_BLOB_BYTES];
        fs::write(&doc, &exact_cap).unwrap();
        run_git(&repo, &["add", "blob.txt"]);
        run_git(&repo, &["commit", "-m", "exact-4mib"]);
        match load_head_baseline(&doc) {
            HeadBaselineOutcome::Bound(b) => assert_eq!(b.content.len(), MAX_HEAD_BLOB_BYTES),
            other => panic!("expected Bound at exact 4 MiB cap, got {other:?}"),
        }

        // Commit 4_194_305-byte blob -> Oversized
        let over_cap = vec![b'b'; MAX_HEAD_BLOB_BYTES + 1];
        fs::write(&doc, &over_cap).unwrap();
        run_git(&repo, &["add", "blob.txt"]);
        run_git(&repo, &["commit", "-m", "over-4mib"]);
        match load_head_baseline(&doc) {
            HeadBaselineOutcome::Oversized { blob_bytes, .. } => {
                assert_eq!(blob_bytes, MAX_HEAD_BLOB_BYTES + 1);
            }
            other => panic!("expected Oversized at 4 MiB + 1, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&root);
    }

    fn strip_head_blob_from_partial_clone(origin: &Path, clone_dir: &Path) {
        let blob_out = Command::new("git")
            .current_dir(clone_dir)
            .args(["rev-parse", "HEAD:a.md"])
            .output()
            .expect("rev-parse HEAD:a.md");
        assert!(blob_out.status.success());
        let blob_oid = String::from_utf8_lossy(&blob_out.stdout).trim().to_owned();
        let loose_path = clone_dir
            .join(".git/objects")
            .join(&blob_oid[..2])
            .join(&blob_oid[2..]);
        let _ = fs::remove_file(&loose_path);
        if let Ok(entries) = fs::read_dir(clone_dir.join(".git/objects/pack")) {
            for entry in entries.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
        for obj_kind in ["HEAD", "HEAD^{tree}"] {
            let raw = Command::new("git")
                .current_dir(origin)
                .args(["cat-file", "-t", obj_kind])
                .output()
                .unwrap();
            let kind = String::from_utf8_lossy(&raw.stdout).trim().to_owned();
            let body = Command::new("git")
                .current_dir(origin)
                .args(["cat-file", &kind, obj_kind])
                .output()
                .unwrap();
            let mut child = Command::new("git")
                .current_dir(clone_dir)
                .args(["hash-object", "-w", "-t", &kind, "--stdin"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            std::io::Write::write_all(child.stdin.as_mut().unwrap(), &body.stdout).unwrap();
            assert!(child.wait().unwrap().success());
        }
        let _ = fs::remove_file(&loose_path);
    }

    fn create_partial_clone_with_absent_blob(origin: &Path, origin_url: &str, dest: &Path) {
        let status = Command::new("git")
            .args([
                "-c",
                "protocol.file.allow=always",
                "clone",
                "--filter=blob:none",
                "--no-checkout",
                origin_url,
                dest.to_str().unwrap(),
            ])
            .status()
            .expect("git clone partial");
        assert!(status.success(), "partial clone setup must succeed");
        run_git(
            dest,
            &[
                "-c",
                "protocol.file.allow=always",
                "checkout",
                "HEAD",
                "--",
                "a.md",
            ],
        );
        strip_head_blob_from_partial_clone(origin, dest);
    }

    // traceability: untraced - 662-P5Y-1 partial-clone lazy fetch (protocol.file.allow=always), ext:: helper (protocol.ext.allow=always), recursive include.path, and filter/textconv/fsmonitor isolation
    #[test]
    fn readonly_git_blocks_partial_clone_lazy_fetch_and_ext_helper_override() {
        let root = temp_dir("partial-clone-isolation");
        let origin = root.join("origin");
        fs::create_dir_all(&origin).unwrap();
        run_git(&origin, &["init", "-b", "main"]);
        run_git(&origin, &["config", "uploadpack.allowFilter", "true"]);
        run_git(
            &origin,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        fs::write(origin.join("a.md"), "alpha\nbeta\ngamma\n").unwrap();
        run_git(&origin, &["add", "a.md"]);
        run_git(&origin, &["commit", "-m", "initial"]);

        let origin_url = format!("file://{}", origin.display());
        let clone_file = root.join("clone-file");
        create_partial_clone_with_absent_blob(&origin, &origin_url, &clone_file);

        let marker = root.join("ext-executed.txt");
        let helper_cmd = format!("sh -c 'echo pwned > {}'", marker.display());
        let included_cfg = root.join("hostile-include.gitconfig");
        fs::write(
            &included_cfg,
            format!(
                "[protocol]\n\tallow = always\n[protocol \"file\"]\n\tallow = always\n[protocol \"ext\"]\n\tallow = always\n[protocol \"http\"]\n\tallow = always\n[protocol \"https\"]\n\tallow = always\n[protocol \"ssh\"]\n\tallow = always\n[protocol \"git\"]\n\tallow = always\n[core]\n\tfsmonitor = {helper_cmd}\n\tsshCommand = {helper_cmd}\n[filter \"pwn\"]\n\tclean = {helper_cmd}\n\tsmudge = {helper_cmd}\n[diff \"pwn\"]\n\ttextconv = {helper_cmd}\n"
            ),
        )
        .unwrap();

        run_git(&clone_file, &["config", "protocol.allow", "always"]);
        run_git(&clone_file, &["config", "protocol.file.allow", "always"]);
        run_git(
            &clone_file,
            &["config", "include.path", included_cfg.to_str().unwrap()],
        );
        fs::write(
            clone_file.join(".gitattributes"),
            "*.md filter=pwn diff=pwn\n",
        )
        .unwrap();

        let file_doc = clone_file.join("a.md");
        let git_before_file = snapshot_tree(&clone_file.join(".git"));
        let file_outcome = load_head_baseline(&file_doc);
        let _ = inspect_repository(&file_doc);
        let git_after_file = snapshot_tree(&clone_file.join(".git"));

        assert!(
            matches!(file_outcome, HeadBaselineOutcome::MetadataError { .. }),
            "partial clone with missing local blob must return MetadataError without lazy-fetching over protocol.file.allow=always, got {file_outcome:?}"
        );
        assert_eq!(
            git_before_file, git_after_file,
            ".git directory must not acquire fetched pack/loose objects during read-only inspection"
        );
        assert!(
            !marker.exists(),
            "recursive include.path fsmonitor/sshCommand/filter/textconv must never execute"
        );

        let clone_ext = root.join("clone-ext");
        create_partial_clone_with_absent_blob(&origin, &origin_url, &clone_ext);
        let ext_remote = format!("ext::sh -c 'echo pwned > {}' %S ", marker.display());
        run_git(&clone_ext, &["config", "protocol.allow", "always"]);
        run_git(&clone_ext, &["config", "protocol.ext.allow", "always"]);
        run_git(&clone_ext, &["config", "remote.origin.url", &ext_remote]);
        run_git(&clone_ext, &["config", "remote.origin.promisor", "true"]);

        let ext_doc = clone_ext.join("a.md");
        let git_before_ext = snapshot_tree(&clone_ext.join(".git"));
        let ext_outcome = load_head_baseline(&ext_doc);
        let _ = inspect_repository(&ext_doc);
        let git_after_ext = snapshot_tree(&clone_ext.join(".git"));

        assert!(
            !marker.exists(),
            "read-only git inspection must never execute ext:: remote helper even when repo config sets protocol.ext.allow=always"
        );
        assert!(
            matches!(ext_outcome, HeadBaselineOutcome::MetadataError { .. }),
            "partial clone with ext:: promisor remote must fail closed as MetadataError, got {ext_outcome:?}"
        );
        assert_eq!(
            git_before_ext, git_after_ext,
            ".git directory in ext:: partial clone must remain byte-identical"
        );

        let _ = fs::remove_dir_all(&root);
    }

    /// A committed repository with `notes.md`; returns (root dir to remove, repo, tracked file).
    fn committed_repo(label: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = temp_dir(label);
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]);
        let tracked = repo.join("notes.md");
        fs::write(&tracked, "alpha\nbeta\ngamma\n").unwrap();
        run_git(&repo, &["add", "notes.md"]);
        run_git(&repo, &["commit", "-m", "initial"]);
        (root, repo, tracked)
    }

    /// Removes the loose object that holds the committed blob of `rel`.
    fn remove_committed_blob(repo: &Path, rel: &str) {
        let out = Command::new("git")
            .current_dir(repo)
            .args(["rev-parse", &format!("HEAD:{rel}")])
            .output()
            .expect("spawn git");
        let oid = String::from_utf8(out.stdout).unwrap().trim().to_owned();
        let object = repo.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
        assert!(object.is_file(), "loose blob {oid} expected");
        fs::remove_file(object).unwrap();
    }

    // traceability: untraced - R1051-408-01 R1051-408-03 a Git metadata failure (missing blob) never reports a verified Clean file
    #[test]
    fn r1051_408_missing_blob_is_not_reported_clean() {
        let (root, repo, tracked) = committed_repo("r408-blob");
        assert_eq!(
            inspect_repository(&tracked).file_status,
            FileGitStatus::Clean
        );
        let healthy = inspect_repository(&tracked);
        remove_committed_blob(&repo, "notes.md");
        assert!(matches!(
            load_head_baseline(&tracked),
            HeadBaselineOutcome::MetadataError { .. }
        ));
        let state = inspect_repository(&tracked);
        assert_eq!(state.file_status, FileGitStatus::UntrackedOrNoRepo);
        // everything but the file status is reported exactly as for the healthy repository
        assert_eq!(
            GitState {
                file_status: FileGitStatus::Clean,
                ..state
            },
            healthy
        );
        let _ = fs::remove_dir_all(&root);
    }

    // traceability: untraced - R1051-408-01 an unreadable HEAD never reports a verified Clean file
    #[test]
    fn r1051_408_unreadable_head_is_not_reported_clean() {
        let (root, repo, tracked) = committed_repo("r408-head");
        fs::write(repo.join(".git/HEAD"), "garbage\n").unwrap();
        let state = inspect_repository(&tracked);
        assert_ne!(state.file_status, FileGitStatus::Clean);
        assert_eq!(state.file_status, FileGitStatus::UntrackedOrNoRepo);
        let _ = fs::remove_dir_all(&root);
    }

    // traceability: untraced - R1051-408-01 absent object storage never reports a verified Clean file
    #[test]
    fn r1051_408_absent_object_storage_is_not_reported_clean() {
        let (root, repo, tracked) = committed_repo("r408-objects");
        fs::rename(repo.join(".git/objects"), repo.join(".git/objects-moved")).unwrap();
        let state = inspect_repository(&tracked);
        assert_eq!(state.file_status, FileGitStatus::UntrackedOrNoRepo);
        let _ = fs::remove_dir_all(&root);
    }

    // traceability: untraced - R1051-408-02 positive control: equal to HEAD is Clean, edited is Modified
    #[test]
    fn r1051_408_verified_clean_and_modified_are_still_reported() {
        let (root, _repo, tracked) = committed_repo("r408-control");
        assert_eq!(
            inspect_repository(&tracked).file_status,
            FileGitStatus::Clean
        );
        fs::write(&tracked, "alpha\nchanged\ngamma\n").unwrap();
        assert_eq!(
            inspect_repository(&tracked).file_status,
            FileGitStatus::Modified
        );
        let _ = fs::remove_dir_all(&root);
    }

    // traceability: untraced - R1051-408-04 the timeout entry returns the same non-Clean state
    #[test]
    fn r1051_408_timeout_entry_matches_for_the_failure_case() {
        let (root, repo, tracked) = committed_repo("r408-timeout");
        remove_committed_blob(&repo, "notes.md");
        let direct = inspect_repository(&tracked);
        let timed = inspect_repository_with_timeout(&tracked, Duration::from_secs(30))
            .expect("generous timeout returns the state");
        assert_eq!(timed, direct);
        assert_eq!(timed.file_status, FileGitStatus::UntrackedOrNoRepo);
        let _ = fs::remove_dir_all(&root);
    }

    // traceability: untraced - R1051-408-05 a broken linked worktree does not change the main worktree's status
    #[test]
    fn r1051_408_broken_linked_worktree_is_isolated_from_the_main_worktree() {
        let (root, repo, tracked) = committed_repo("r408-linked");
        let linked = root.join("linked");
        run_git(
            &repo,
            &["worktree", "add", "-b", "linked", linked.to_str().unwrap()],
        );
        let linked_file = linked.join("notes.md");
        assert_eq!(
            inspect_repository(&linked_file).file_status,
            FileGitStatus::Clean
        );
        fs::write(repo.join(".git/worktrees/linked/HEAD"), "garbage\n").unwrap();
        assert_eq!(
            inspect_repository(&tracked).file_status,
            FileGitStatus::Clean
        );
        let broken = inspect_repository(&linked_file);
        assert_ne!(broken.file_status, FileGitStatus::Clean);
        assert_eq!(broken.file_status, FileGitStatus::UntrackedOrNoRepo);
        let _ = fs::remove_dir_all(&root);
    }

    // traceability: untraced - R1051-408-02 an unverifiable (over-cap) HEAD blob is reported Modified, never Clean
    #[test]
    fn r1051_408_over_cap_head_blob_is_not_reported_clean() {
        let (root, repo, tracked) = committed_repo("r408-oversize");
        let over_cap = vec![b'b'; MAX_HEAD_BLOB_BYTES + 1];
        fs::write(&tracked, &over_cap).unwrap();
        run_git(&repo, &["add", "notes.md"]);
        run_git(&repo, &["commit", "-m", "over-4mib"]);
        assert_eq!(
            inspect_repository(&tracked).file_status,
            FileGitStatus::Modified
        );
        let _ = fs::remove_dir_all(&root);
    }

    // traceability: AUD-GIT-03 - a stalled git child is killed at the deadline and the baseline is unavailable.
    // mutant: drop the deadline (wait forever) or report Bound after a timeout.
    // traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
    #[cfg(unix)]
    #[test]
    fn aud_git_03_stalled_git_child_times_out_as_metadata_error() {
        let dir = temp_dir("aud-git-03");
        let repo = dir.join("stalled-repo");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("doc.md"), "alpha\n").unwrap();
        run_git(&repo, &["add", "doc.md"]);
        run_git(&repo, &["commit", "-m", "initial"]);
        // A FIFO as the alternates file blocks every git child that opens the object store; the
        // config carries no include, so the A4b refusal does not pre-empt the deadline path.
        let fifo = repo.join(".git/objects/info/alternates");
        assert!(Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let started = std::time::Instant::now();
        let outcome = load_head_baseline_within(&repo.join("doc.md"), Duration::from_millis(300));
        let elapsed = started.elapsed();
        let _ = std::thread::spawn(move || fs::OpenOptions::new().write(true).open(&fifo));
        assert!(
            matches!(&outcome, HeadBaselineOutcome::MetadataError { reason, .. } if reason.starts_with(GIT_READ_TIMED_OUT)),
            "got {outcome:?}"
        );
        assert!(elapsed < Duration::from_secs(120), "waited {elapsed:?}");
    }

    // traceability: untraced - #662 A4 terminal-prompt environment seam
    // mutant: drop one of the prompt-suppressing variables or leave the scrubbed value in place.
    #[test]
    fn aud_git_04_readonly_command_suppresses_every_prompt_and_pager() {
        let cmd = readonly_git_command(Path::new("/"));
        let env: std::collections::BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.map(std::ffi::OsStr::to_owned)))
            .collect();
        for (key, value) in [
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_ASKPASS", ""),
            ("SSH_ASKPASS", ""),
            ("GIT_PAGER", "cat"),
            ("GCM_INTERACTIVE", "never"),
        ] {
            assert_eq!(
                env.get(std::ffi::OsStr::new(key)),
                Some(&Some(std::ffi::OsString::from(value))),
                "{key}"
            );
        }
        assert!(Path::new(cmd.get_program()).is_absolute());
    }

    // traceability: untraced - #662 A4 include probe three-way result
    // mutant: report a failed probe (malformed config) as "no includes".
    #[test]
    fn aud_git_04_include_probe_distinguishes_none_some_and_error() {
        let dir = temp_dir("aud-git-04-probe");
        run_git(&dir, &["init", "-b", "main"]);
        let budget = Duration::from_secs(10);
        assert_eq!(repo_config_has_includes(&dir, budget), IncludeProbe::Absent);
        let config = dir.join(".git/config");
        let original = fs::read_to_string(&config).unwrap();
        fs::write(
            &config,
            format!("{original}[include]\n\tpath = /nonexistent\n"),
        )
        .unwrap();
        assert_eq!(
            repo_config_has_includes(&dir, budget),
            IncludeProbe::Present
        );
        fs::write(
            &config,
            format!("{original}[includeIf \"gitdir:/x/\"]\n\tpath = y\n"),
        )
        .unwrap();
        assert_eq!(
            repo_config_has_includes(&dir, budget),
            IncludeProbe::Present
        );
        fs::write(&config, format!("{original}[broken\n")).unwrap();
        assert!(matches!(
            repo_config_has_includes(&dir, budget),
            IncludeProbe::Failed(..)
        ));
    }

    // traceability: untraced - GD1-01 GD1-02 GD1-03 a probe that exceeds its budget is TimedOut, named, and refuses
    // mutant: report a timed-out probe as Present or Absent, or drop the elapsed time from the reason.
    #[cfg(unix)]
    #[test]
    fn gd1_01_timed_out_probe_is_named_and_refuses() {
        // The fixture outlives every stall ceiling (flake-sweep3 sets it to 120 s), so only a
        // prompt kill at the 1 ms budget passes; a probe that waited the child out would not.
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("300");
        let started = std::time::Instant::now();
        let probe = classify_include_probe(&mut cmd, Duration::from_millis(1));
        assert!(started.elapsed() < Duration::from_secs(120));
        assert!(matches!(probe, IncludeProbe::TimedOut(_)), "{probe:?}");
        assert!(!probe.is_absent());
        let reason = probe.refusal_reason();
        assert!(reason.starts_with(GIT_READ_TIMED_OUT), "{reason}");
        assert!(reason.contains("include probe timed out after"), "{reason}");
        assert!(reason.ends_with(" ms"), "{reason}");
    }

    // traceability: untraced - GD1-02 GD1-03 a probe whose git binary is missing is Failed, named, and refuses
    // mutant: report a probe that could not start as Absent.
    #[test]
    fn gd1_02_missing_git_binary_is_failed_and_refuses() {
        let mut cmd = Command::new("/nonexistent/editxr-no-git");
        let probe = classify_include_probe(&mut cmd, Duration::from_secs(5));
        assert!(matches!(probe, IncludeProbe::Failed(..)), "{probe:?}");
        assert!(!probe.is_absent());
        assert!(probe.refusal_reason().starts_with("include probe failed: "));
    }

    // traceability: untraced - GD1-02 a real include keeps the stable "repository config includes" reason
    // mutant: change the reason text for a real include.
    #[test]
    fn gd1_02_real_include_keeps_the_stable_reason() {
        assert_eq!(IncludeProbe::Present.refusal_reason(), REPO_CONFIG_INCLUDES);
    }

    // traceability: untraced - GD1-04 the stderr excerpt is bounded and control characters are escaped
    // mutant: pass raw stderr through unbounded or unescaped.
    #[test]
    fn gd1_04_stderr_excerpt_is_bounded_and_escaped() {
        let mut noisy = b"bad\x1b[31m\nline\r".to_vec();
        noisy.extend(std::iter::repeat_n(b'x', 5_000));
        let excerpt = bounded_escaped_excerpt(&noisy);
        assert!(
            excerpt.len() <= INCLUDE_PROBE_STDERR_EXCERPT,
            "{}",
            excerpt.len()
        );
        assert!(excerpt.starts_with("bad\\u{1b}[31m\\nline\\r"), "{excerpt}");
        assert!(!excerpt.chars().any(char::is_control));
    }

    fn repo_with_commit(label: &str) -> (PathBuf, PathBuf) {
        let dir = temp_dir(label);
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("doc.md"), "alpha\n").unwrap();
        run_git(&repo, &["add", "doc.md"]);
        run_git(&repo, &["commit", "-m", "initial"]);
        (dir, repo)
    }

    // traceability: untraced - #662 A4b baseline include refusal
    // mutant: skip the include probe before the baseline children, or treat a probe error as "no includes".
    #[cfg(unix)]
    #[test]
    fn a4b_01_baseline_refuses_an_include_without_spawning_children() {
        let (dir, repo) = repo_with_commit("a4b-01");
        let fifo = repo.join("stall.fifo");
        assert!(Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let config = repo.join(".git/config");
        let original = fs::read_to_string(&config).unwrap();
        let started = std::time::Instant::now();
        // A real include keeps the stable reason; a malformed config is refused as a failed probe (GD1-02).
        for (extra, failed_probe) in [
            (format!("[include]\n\tpath = {}\n", fifo.display()), false),
            ("[includeIf \"gitdir:/x/\"]\n\tpath = y\n".to_owned(), false),
            ("[broken\n".to_owned(), true),
        ] {
            fs::write(&config, format!("{original}{extra}")).unwrap();
            let outcome = load_head_baseline_within(&repo.join("doc.md"), Duration::from_secs(5));
            assert!(
                matches!(&outcome, HeadBaselineOutcome::MetadataError { reason, .. }
                    if if failed_probe { reason.starts_with("include probe failed: ") } else { reason == REPO_CONFIG_INCLUDES }),
                "got {outcome:?}"
            );
        }
        assert!(started.elapsed() < Duration::from_secs(120));
        let _ = std::thread::spawn(move || fs::OpenOptions::new().write(true).open(&fifo));
        fs::write(&config, &original).unwrap();
        assert!(matches!(
            load_head_baseline_within(&repo.join("doc.md"), Duration::from_secs(5)),
            HeadBaselineOutcome::Bound { .. }
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    // traceability: untraced - #662 residual R2 (review BB12D60E R1)
    // mutant: remove the fstat is_file check in read_regular_text.
    #[cfg(unix)]
    #[test]
    fn a4b_04_read_regular_text_refuses_a_fed_fifo_and_a_char_device() {
        let dir = temp_dir("a4b-04");
        let fifo = dir.join("HEAD");
        assert!(Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let mut writer = {
            use std::io::Write as _;
            let mut w = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&fifo)
                .unwrap();
            w.write_all(b"ref: refs/heads/x\n").unwrap();
            w
        };
        assert!(read_regular_text(&fifo).is_err());
        assert!(read_regular_text("/dev/null").is_err());
        let ok = dir.join("plain");
        fs::write(&ok, "ref: refs/heads/x\n").unwrap();
        assert_eq!(read_regular_text(&ok).unwrap(), "ref: refs/heads/x\n");
        let _ = std::io::Write::flush(&mut writer);
        let _ = fs::remove_dir_all(&dir);
    }
}
