//! Git blame tooltip and line provenance provider (spec §18, Wave 5).
//!
//! Parses and formats Git blame metadata for display in editor tooltips or status overlays
//! without blocking input latency (non-fatal, spec §28).

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Parsed blame metadata for a single line in a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameTooltip {
    /// 1-indexed line number in the document.
    pub line_number: usize,
    /// Abbreviated commit hash (typically 7-8 characters).
    pub commit_hash: String,
    /// Name of the commit author.
    pub author: String,
    /// Author email if available.
    pub author_mail: Option<String>,
    /// Unix timestamp of the commit in seconds.
    pub timestamp: i64,
    /// Summary / subject line of the commit message.
    pub summary: String,
}

impl BlameTooltip {
    /// Formats the blame metadata into a compact single-line tooltip preview.
    ///
    /// Example output: `[a1b2c3d] Jane Doe: fix(core): prevent buffer race`
    #[must_use]
    pub fn formatted_preview(&self) -> String {
        let short_hash: String = sanitize_blame_field(&self.commit_hash)
            .chars()
            .take(8)
            .collect();
        let author = sanitize_blame_field(&self.author);
        let summary = sanitize_blame_field(&self.summary);

        format!("[{short_hash}] {author}: {summary}")
    }
}

/// Combined stdout+stderr byte cap for one blame query (`R935-GIT2-06`).
pub const BLAME_OUTPUT_CAP: usize = 65_536;
/// Wall-clock execution budget for one blame query (`R935-GIT2-06`).
pub const BLAME_DEADLINE: Duration = Duration::from_secs(2);
/// Maximum characters kept for each displayed blame field (`R935-GIT2-04`).
pub const BLAME_FIELD_CHARS: usize = 1_024;

/// Why a porcelain blame record was refused (`R935-GIT2-04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlameParseError {
    /// Output was empty.
    Empty,
    /// First line is not `<oid> <orig> <final> <count>` with a valid object ID.
    BadHeader,
    /// Object ID is all zeros: an uncommitted line, never an attribution.
    Uncommitted,
    /// Returned final line differs from the requested line.
    LineMismatch,
    /// `author-time` is missing or not an integer.
    BadTime,
    /// Neither an author nor a summary was supplied.
    NoMetadata,
}

fn is_lower_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Replaces terminal control and bidi-override characters and caps the field at
/// [`BLAME_FIELD_CHARS`] characters (`R935-GIT2-04`).
#[must_use]
pub fn sanitize_blame_field(raw: &str) -> String {
    raw.trim()
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}') {
                '?'
            } else {
                c
            }
        })
        .take(BLAME_FIELD_CHARS)
        .collect()
}

/// Parses Git porcelain blame output (`git blame -p`) for a targeted line.
///
/// Compatibility wrapper over [`parse_porcelain_blame_checked`] accepting SHA-1 or SHA-256
/// object IDs.
#[must_use]
pub fn parse_porcelain_blame(porcelain_output: &str, target_line: usize) -> Option<BlameTooltip> {
    let first = porcelain_output.lines().next().unwrap_or("");
    let oid_len = first.split_whitespace().next().map_or(0, str::len);
    parse_porcelain_blame_checked(porcelain_output, target_line, oid_len).ok()
}

// BAR-01: after content, refuse another complete attribution record or source line.
fn is_additional_blame_record(line: &str) -> bool {
    let mut fields = line.split(' ');
    let another_header = fields
        .next()
        .is_some_and(|oid| matches!(oid.len(), 40 | 64) && is_lower_hex(oid))
        && (0..3).all(|_| {
            fields.next().is_some_and(|field| {
                !field.is_empty() && field.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
        && fields.next().is_none();
    line.starts_with('\t') || another_header
}

/// Strictly parses single-line porcelain blame output (`R935-GIT2-04`).
///
/// `oid_hex_len` is the repository's full object-ID length (40 or 64); the header must carry a
/// lowercase-hex ID of exactly that length, which must not be all zeros, and its final line
/// must equal `target_line`. Unknown optional metadata is ignored.
///
/// # Errors
/// Returns the first [`BlameParseError`] encountered.
pub fn parse_porcelain_blame_checked(
    porcelain_output: &str,
    target_line: usize,
    oid_hex_len: usize,
) -> Result<BlameTooltip, BlameParseError> {
    if porcelain_output.trim().is_empty() {
        return Err(BlameParseError::Empty);
    }
    let mut lines = porcelain_output.lines();
    let first_line = lines.next().ok_or(BlameParseError::Empty)?;
    let parts: Vec<&str> = first_line.split(' ').collect();
    if parts.len() != 4 || !matches!(oid_hex_len, 40 | 64) {
        return Err(BlameParseError::BadHeader);
    }
    let commit_hash = parts[0];
    if commit_hash.len() != oid_hex_len || !is_lower_hex(commit_hash) {
        return Err(BlameParseError::BadHeader);
    }
    if commit_hash.bytes().all(|b| b == b'0') {
        return Err(BlameParseError::Uncommitted);
    }
    if parts[1..]
        .iter()
        .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err(BlameParseError::BadHeader);
    }
    let numbers: Vec<usize> = parts[1..]
        .iter()
        .map(|p| p.parse::<usize>().ok())
        .collect::<Option<_>>()
        .ok_or(BlameParseError::BadHeader)?;
    if numbers[0] == 0 || numbers[1] == 0 || target_line == 0 {
        return Err(BlameParseError::BadHeader);
    }
    if numbers[1] != target_line {
        return Err(BlameParseError::LineMismatch);
    }
    if numbers[2] != 1 {
        return Err(BlameParseError::BadHeader);
    }

    let mut author = String::new();
    let mut author_mail = None;
    let mut timestamp = None;
    let mut summary = String::new();
    let mut saw_content_line = false;
    let mut seen_metadata = [false; 4];

    for line in lines {
        if saw_content_line {
            if is_additional_blame_record(line) {
                return Err(BlameParseError::BadHeader);
            }
            // Keep ignoring trailing metadata without accepting a second attribution.
            continue;
        }
        if line.starts_with('\t') {
            saw_content_line = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("author ") {
            if std::mem::replace(&mut seen_metadata[0], true) {
                return Err(BlameParseError::BadHeader);
            }
            author = sanitize_blame_field(rest);
        } else if let Some(rest) = line.strip_prefix("author-mail ") {
            if std::mem::replace(&mut seen_metadata[1], true) {
                return Err(BlameParseError::BadHeader);
            }
            author_mail = Some(sanitize_blame_field(
                rest.trim().trim_start_matches('<').trim_end_matches('>'),
            ));
        } else if let Some(rest) = line.strip_prefix("author-time ") {
            if std::mem::replace(&mut seen_metadata[2], true) {
                return Err(BlameParseError::BadHeader);
            }
            timestamp = rest.trim().parse::<i64>().ok();
        } else if let Some(rest) = line.strip_prefix("summary ") {
            if std::mem::replace(&mut seen_metadata[3], true) {
                return Err(BlameParseError::BadHeader);
            }
            summary = sanitize_blame_field(rest);
        }
    }

    if !saw_content_line {
        return Err(BlameParseError::BadHeader);
    }

    let timestamp = timestamp.ok_or(BlameParseError::BadTime)?;
    if author.is_empty() && summary.is_empty() {
        return Err(BlameParseError::NoMetadata);
    }

    Ok(BlameTooltip {
        line_number: target_line,
        commit_hash: commit_hash.to_owned(),
        author: if author.is_empty() {
            "Unknown".to_string()
        } else {
            author
        },
        author_mail,
        timestamp,
        summary: if summary.is_empty() {
            "No commit message".to_string()
        } else {
            summary
        },
    })
}

/// Formats a Unix timestamp as `YYYY-MM-DD HH:MM:SS UTC` without any locale or clock access.
#[must_use]
pub fn format_blame_time(timestamp: i64) -> String {
    let days = timestamp.div_euclid(86_400);
    let secs = timestamp.rem_euclid(86_400);
    // Civil-from-days (proleptic Gregorian), Howard Hinnant's algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        secs / 3_600,
        secs % 3_600 / 60,
        secs % 60
    )
}

/// Fixed inputs of one pinned single-line blame query (`R935-GIT2-01`, `R935-GIT2-06`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameRequest {
    /// Canonical worktree root the query runs in.
    pub worktree_root: PathBuf,
    /// Worktree-relative slash path, passed literally after `--`.
    pub relative_path: String,
    /// Full `HEAD` object ID the query is pinned to.
    pub head_oid: String,
    /// 1-based line number.
    pub line: usize,
}

/// Why a blame query produced no attribution (`R935-GIT2-02`, `R935-GIT2-05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlameUnavailable {
    /// Request fields failed validation; no process was started.
    InvalidRequest,
    /// The installed Git or repository configuration cannot keep the read-only boundary.
    BoundaryUnenforceable,
    /// Git could not be started or exited unsuccessfully.
    Failed,
    /// The query exceeded the execution deadline and was stopped.
    Timeout,
    /// The query exceeded the output cap and was stopped.
    Overflow,
    /// Output did not parse as an attribution for the requested line.
    Malformed,
}

impl BlameUnavailable {
    /// Deterministic, bounded notice text.
    #[must_use]
    pub fn notice(self) -> &'static str {
        match self {
            Self::InvalidRequest => "Blame unavailable: invalid request",
            Self::BoundaryUnenforceable => {
                "Blame unavailable: read-only Git boundary not enforceable"
            }
            Self::Failed => "Blame unavailable: Git query failed",
            Self::Timeout => "Blame unavailable: query timed out",
            Self::Overflow => "Blame unavailable: query output too large",
            Self::Malformed => "Blame unavailable: malformed Git output",
        }
    }
}

/// Deterministic provider of single-line blame (`R935-GIT2-01`, STE notes).
pub trait BlameProvider: Send + Sync {
    /// Runs one blame query for exactly `request`.
    ///
    /// # Errors
    /// Returns [`BlameUnavailable`] for every refusal, failure or boundary violation.
    fn blame_line(&self, request: &BlameRequest) -> Result<BlameTooltip, BlameUnavailable>;
}

/// Captured output of a bounded child process.
#[derive(Debug)]
pub struct BoundedOutput {
    /// Captured stdout.
    pub stdout: Vec<u8>,
    /// Captured stderr.
    pub stderr: Vec<u8>,
    /// Whether the child exited successfully.
    pub success: bool,
}

fn drain_capped<R: Read + Send + 'static>(
    mut pipe: R,
    total: Arc<AtomicUsize>,
    overflow: Arc<AtomicBool>,
    cap: usize,
) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut chunk = [0u8; 8_192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let seen = total.fetch_add(n, Ordering::SeqCst) + n;
                    if seen > cap {
                        overflow.store(true, Ordering::SeqCst);
                        break;
                    }
                    kept.extend_from_slice(&chunk[..n]);
                }
            }
        }
        kept
    })
}

/// Runs `cmd` with piped output, enforcing `cap` combined stdout+stderr bytes while draining
/// and `deadline` wall-clock time. On overflow or timeout only the owned child is killed and
/// reaped (`R935-GIT2-06`).
///
/// # Errors
/// [`BlameUnavailable::Failed`] on spawn failure, [`BlameUnavailable::Overflow`] when the cap
/// is exceeded, [`BlameUnavailable::Timeout`] when the deadline passes.
pub fn run_bounded(
    cmd: &mut Command,
    cap: usize,
    deadline: Instant,
) -> Result<BoundedOutput, BlameUnavailable> {
    run_bounded_with_deadline(cmd, cap, || Ok(deadline))
}

/// Test seam for choosing the deadline after the child has started. The public function above
/// supplies its already-computed deadline immediately, preserving its production semantics.
fn run_bounded_with_deadline(
    cmd: &mut Command,
    cap: usize,
    deadline_after_spawn: impl FnOnce() -> Result<Instant, BlameUnavailable>,
) -> Result<BoundedOutput, BlameUnavailable> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| BlameUnavailable::Failed)?;
    let deadline = match deadline_after_spawn() {
        Ok(deadline) => deadline,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    let total = Arc::new(AtomicUsize::new(0));
    let overflow = Arc::new(AtomicBool::new(false));
    let out_h = child
        .stdout
        .take()
        .map(|p| drain_capped(p, Arc::clone(&total), Arc::clone(&overflow), cap));
    let err_h = child
        .stderr
        .take()
        .map(|p| drain_capped(p, Arc::clone(&total), Arc::clone(&overflow), cap));
    let stop = |child: &mut std::process::Child, why: BlameUnavailable| {
        let _ = child.kill();
        let _ = child.wait();
        why
    };
    let status = loop {
        if overflow.load(Ordering::SeqCst) {
            return Err(stop(&mut child, BlameUnavailable::Overflow));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(_) => return Err(stop(&mut child, BlameUnavailable::Failed)),
        }
        if Instant::now() >= deadline {
            return Err(stop(&mut child, BlameUnavailable::Timeout));
        }
        thread::sleep(Duration::from_millis(2));
    };
    // An orphan that inherited the pipes keeps them open after the child exits: wait for the drain
    // threads only until the deadline and abandon them after that (`R3`).
    while [&out_h, &err_h]
        .iter()
        .any(|h| h.as_ref().is_some_and(|h| !h.is_finished()))
    {
        if Instant::now() >= deadline {
            return Err(BlameUnavailable::Timeout);
        }
        thread::sleep(Duration::from_millis(2));
    }
    let stdout = out_h.map_or_else(Vec::new, |h| h.join().unwrap_or_default());
    let stderr = err_h.map_or_else(Vec::new, |h| h.join().unwrap_or_default());
    if overflow.load(Ordering::SeqCst) || total.load(Ordering::SeqCst) > cap {
        return Err(BlameUnavailable::Overflow);
    }
    Ok(BoundedOutput {
        stdout,
        stderr,
        success: status.success(),
    })
}

/// Production blame provider: one fixed pinned local `git blame` (`R935-GIT2-01`, `R935-GIT2-06`).
#[derive(Debug, Clone, Copy)]
pub struct LocalGitBlameProvider {
    /// Combined output cap in bytes.
    pub output_cap: usize,
    /// Execution budget covering every process of one query.
    pub deadline: Duration,
}

impl Default for LocalGitBlameProvider {
    fn default() -> Self {
        Self {
            output_cap: BLAME_OUTPUT_CAP,
            deadline: BLAME_DEADLINE,
        }
    }
}

fn request_is_valid(request: &BlameRequest) -> bool {
    matches!(request.head_oid.len(), 40 | 64)
        && is_lower_hex(&request.head_oid)
        && request.line >= 1
        && !request.relative_path.is_empty()
        && !request.relative_path.contains('\0')
        && request.worktree_root.is_absolute()
}

/// True when any configured name could make blame run a text-conversion helper.
fn config_names_enable_textconv(names: &str) -> bool {
    names.lines().any(|name| {
        let lower = name.to_ascii_lowercase();
        lower.starts_with("diff.") && lower.ends_with(".textconv")
    })
}

impl BlameProvider for LocalGitBlameProvider {
    fn blame_line(&self, request: &BlameRequest) -> Result<BlameTooltip, BlameUnavailable> {
        if !request_is_valid(request) {
            return Err(BlameUnavailable::InvalidRequest);
        }
        let deadline = Instant::now() + self.deadline;

        // A repository include makes git open whatever it names: refuse before any other child (`A4b`).
        let remaining_budget = deadline.saturating_duration_since(Instant::now());
        if !super::repo_config_has_includes(&request.worktree_root, remaining_budget).is_absent() {
            return Err(if Instant::now() >= deadline {
                BlameUnavailable::Timeout
            } else {
                BlameUnavailable::BoundaryUnenforceable
            });
        }

        // Fail closed when repository configuration defines a text-conversion helper:
        // blame would run it, and there is no switch that disables it.
        let mut probe = super::readonly_git_command(&request.worktree_root);
        probe.args(["config", "--no-includes", "--name-only", "--list"]);
        let probed = run_bounded(&mut probe, self.output_cap, deadline)?;
        if !probed.success {
            return Err(BlameUnavailable::BoundaryUnenforceable);
        }
        if config_names_enable_textconv(&String::from_utf8_lossy(&probed.stdout)) {
            return Err(BlameUnavailable::BoundaryUnenforceable);
        }

        let range = format!("{0},{0}", request.line);
        let mut blame = super::readonly_git_command(&request.worktree_root);
        blame
            .args([
                "-c",
                "blame.ignoreRevsFile=",
                "-c",
                "core.attributesFile=/dev/null",
            ])
            .args(["blame", "--porcelain", "-L", &range])
            .arg(&request.head_oid)
            .args(["--", &request.relative_path]);
        let remaining = self
            .output_cap
            .saturating_sub(probed.stdout.len() + probed.stderr.len());
        let out = run_bounded(&mut blame, remaining, deadline)?;
        if !out.success {
            return Err(BlameUnavailable::Failed);
        }
        let text = String::from_utf8(out.stdout).map_err(|_| BlameUnavailable::Malformed)?;
        parse_porcelain_blame_checked(&text, request.line, request.head_oid.len())
            .map_err(|_| BlameUnavailable::Malformed)
    }
}

#[cfg(test)]
#[path = "blame_tests.rs"]
mod blame_tests;

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: untraced - porcelain blame parser unit test (Wave 5)
    #[test]
    fn test_parse_valid_porcelain_blame() {
        let sample = "\
4827104b281f9a2e6e30b14c382b68c92f4e9188 10 10 1
author Alex Rivera
author-mail <admin@example.com>
author-time 1726704000
author-tz -0400
committer Alex Rivera
committer-mail <admin@example.com>
committer-time 1726704000
committer-tz -0400
summary feat(tui): scaffold gutter diff and blame tooltips
filename src/main.rs
\tprintln!(\"hello\");";

        let parsed = parse_porcelain_blame(sample, 10).expect("should parse");
        assert_eq!(parsed.line_number, 10);
        assert_eq!(parsed.author, "Alex Rivera");
        assert_eq!(parsed.author_mail.as_deref(), Some("admin@example.com"));
        assert_eq!(parsed.timestamp, 1_726_704_000);
        assert_eq!(
            parsed.summary,
            "feat(tui): scaffold gutter diff and blame tooltips"
        );
        assert_eq!(
            parsed.formatted_preview(),
            "[4827104b] Alex Rivera: feat(tui): scaffold gutter diff and blame tooltips"
        );
    }

    // traceability: untraced - empty or junk blame output parser unit test (Wave 5)
    #[test]
    fn test_parse_empty_or_junk_output() {
        assert!(parse_porcelain_blame("", 1).is_none());
        assert!(parse_porcelain_blame("   \n\t  ", 1).is_none());
    }

    const OID: &str = "4827104b281f9a2e6e30b14c382b68c92f4e9188";

    fn record(header: &str, extra: &str) -> String {
        format!("{header}\nauthor Ann\nauthor-mail <a@example.com>\nauthor-time 1700000000\nauthor-tz +0000\n{extra}summary subject\nfilename f.md\n\tbody\n")
    }

    // traceability: untraced - R935-GIT2-04 parser accepts exactly the requested line with a full committed object id
    #[test]
    fn checked_parser_accepts_matching_record_and_ignores_unknown_metadata() {
        let out = record(
            &format!("{OID} 7 3 1"),
            "previous deadbeef f.md\nboundary\n",
        );
        let t = parse_porcelain_blame_checked(&out, 3, 40).expect("valid");
        assert_eq!((t.line_number, t.commit_hash.as_str()), (3, OID));
        assert_eq!((t.author.as_str(), t.timestamp), ("Ann", 1_700_000_000));
        let sha256 = "a".repeat(64);
        assert!(
            parse_porcelain_blame_checked(&record(&format!("{sha256} 1 1 1"), ""), 1, 64).is_ok()
        );
    }

    // traceability: untraced - R935-GIT2-04 malformed headers, wrong line, zero or non-hex ids and bad times are refused
    // mutant: ignore the returned final line, accept a zero id, or default an invalid time to 0
    #[test]
    fn checked_parser_refuses_fabricated_or_mismatched_attribution() {
        let zero = "0".repeat(40);
        let cases: [(String, usize, usize, BlameParseError); 11] = [
            (
                record(&format!("{OID} 3 4 1"), ""),
                3,
                40,
                BlameParseError::LineMismatch,
            ),
            (
                record(&format!("{zero} 3 3 1"), ""),
                3,
                40,
                BlameParseError::Uncommitted,
            ),
            (
                record(&format!("{} 3 3 1", "g".repeat(40)), ""),
                3,
                40,
                BlameParseError::BadHeader,
            ),
            (
                record(&format!("{} 3 3 1", OID.to_uppercase()), ""),
                3,
                40,
                BlameParseError::BadHeader,
            ),
            (
                record(&format!("{} 3 3 1", &OID[..39]), ""),
                3,
                40,
                BlameParseError::BadHeader,
            ),
            (
                record(&format!("{OID} 3 3 1"), ""),
                3,
                64,
                BlameParseError::BadHeader,
            ),
            (
                record(&format!("{OID} x 3 1"), ""),
                3,
                40,
                BlameParseError::BadHeader,
            ),
            (
                record(&format!("{OID} 3 3"), ""),
                3,
                40,
                BlameParseError::BadHeader,
            ),
            (
                record(&format!("{OID} 3 3 2"), ""),
                3,
                40,
                BlameParseError::BadHeader,
            ),
            (
                record(&format!("{OID} 3 3 1"), "")
                    .replace("author-time 1700000000", "author-time soon"),
                3,
                40,
                BlameParseError::BadTime,
            ),
            (
                record(&format!("{OID} 3 3 1"), "").replace("author-time 1700000000\n", ""),
                3,
                40,
                BlameParseError::BadTime,
            ),
        ];
        for (out, line, len, want) in cases {
            assert_eq!(
                parse_porcelain_blame_checked(&out, line, len),
                Err(want),
                "{out}"
            );
        }
        assert_eq!(
            parse_porcelain_blame_checked("", 1, 40),
            Err(BlameParseError::Empty)
        );
        assert!(parse_porcelain_blame(&record(&format!("{zero} 3 3 1"), ""), 3).is_none());
    }

    // traceability: untraced - R935-GIT2-04 display text is control-free and capped at 1,024 characters without splitting Unicode
    #[test]
    fn display_fields_are_sanitized_and_bounded_without_panic() {
        let nasty = "\u{1b}[31mred\u{9b}x\u{202e}rtl\u{7}";
        let out =
            record(&format!("{OID} 1 1 1"), "").replace("author Ann", &format!("author {nasty}"));
        let t = parse_porcelain_blame_checked(&out, 1, 40).unwrap();
        assert_eq!(t.author, "?[31mred?x?rtl?");
        let long = "é".repeat(5_000) + "\u{1f600}";
        assert_eq!(
            sanitize_blame_field(&long).chars().count(),
            BLAME_FIELD_CHARS
        );
        let out = record(&format!("{OID} 1 1 1"), "")
            .replace("summary subject", &format!("summary {long}"));
        let t = parse_porcelain_blame_checked(&out, 1, 40).unwrap();
        assert_eq!(t.summary.chars().count(), BLAME_FIELD_CHARS);
    }

    // traceability: untraced - R935-GIT2-01 timestamps render as deterministic UTC text
    #[test]
    fn blame_time_formats_utc_without_a_clock() {
        assert_eq!(format_blame_time(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_blame_time(1_700_000_000), "2023-11-14 22:13:20 UTC");
        assert_eq!(format_blame_time(-1), "1969-12-31 23:59:59 UTC");
        assert_eq!(format_blame_time(951_782_400), "2000-02-29 00:00:00 UTC");
    }

    // traceability: untraced - R935-GIT2-06 repository text-conversion helpers make the read-only boundary unenforceable
    #[test]
    fn textconv_config_names_are_detected_case_insensitively() {
        assert!(config_names_enable_textconv(
            "core.bare\ndiff.Foo.Bar.TextConv\n"
        ));
        assert!(!config_names_enable_textconv(
            "diff.algorithm\ncore.sshcommand\nremote.origin.url\n"
        ));
    }

    // traceability: untraced - R935-GIT2-06 invalid requests start no process
    #[test]
    fn invalid_requests_are_refused_before_any_process() {
        let good = BlameRequest {
            worktree_root: PathBuf::from("/nonexistent-root-for-blame-test"),
            relative_path: "a.md".into(),
            head_oid: OID.into(),
            line: 1,
        };
        let provider = LocalGitBlameProvider::default();
        for bad in [
            BlameRequest {
                line: 0,
                ..good.clone()
            },
            BlameRequest {
                head_oid: "HEAD".into(),
                ..good.clone()
            },
            BlameRequest {
                head_oid: "main~1".into(),
                ..good.clone()
            },
            BlameRequest {
                relative_path: String::new(),
                ..good.clone()
            },
            BlameRequest {
                relative_path: "a\0b".into(),
                ..good.clone()
            },
            BlameRequest {
                worktree_root: PathBuf::from("rel"),
                ..good.clone()
            },
        ] {
            assert_eq!(
                provider.blame_line(&bad).unwrap_err(),
                BlameUnavailable::InvalidRequest
            );
        }
        // A valid request reaches the process layer (and fails there, not in validation).
        assert_ne!(
            provider.blame_line(&good).unwrap_err(),
            BlameUnavailable::InvalidRequest
        );
    }

    #[cfg(unix)]
    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[cfg(unix)]
    fn soon(ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(ms)
    }

    // traceability: untraced - R935-GIT2-06, FB1-01, FB1-02 (#253) the cap is exact (65,536 bytes pass, 65,537 overflow, stdout and stderr share it) and load-safe under a 2 s per-read child delay without changing production bounded runner or deadline behaviour
    // mutant: remove the cap check, count only stdout against the cap, off-by-one the comparison, or keep a 5 s wall-clock deadline that times out under a 2 s per-read delay
    #[cfg(unix)]
    #[test]
    fn bounded_runner_enforces_the_combined_output_cap_exactly() {
        // Model 121 seconds of lost scheduling without sleeping for two minutes.
        // Return a REAL backdated deadline, not a synthetic Timeout. The child
        // remains at its release barrier if the budget has already expired, so
        // the production runner's timeout loop must decide that case.
        fn after_scheduling_delay(
            deadline: Instant,
            scheduling_delay: Duration,
        ) -> Result<Instant, BlameUnavailable> {
            deadline
                .checked_sub(scheduling_delay)
                .ok_or(BlameUnavailable::Failed)
        }
        struct ReleaseFile(std::path::PathBuf);
        impl Drop for ReleaseFile {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let cap_budget = Duration::from_secs(600);
        let cap_deadline = || Instant::now() + cap_budget;
        let release_path = crate::test_tmp::temp_dir()
            .join(format!("editxr-blame-cap-release-{}", std::process::id()));
        assert!(!release_path.exists(), "release fixture must start absent");
        let release = ReleaseFile(release_path);
        let mut delayed_command = sh(
            "while [ ! -e \"$EDITXR_BLAME_CAP_RELEASE\" ]; do sleep 0.01; done; head -c 32768 /dev/zero; head -c 32769 /dev/zero >&2",
        );
        delayed_command.env("EDITXR_BLAME_CAP_RELEASE", &release.0);
        let delayed_over =
            run_bounded_with_deadline(&mut delayed_command, BLAME_OUTPUT_CAP, || {
                let deadline = after_scheduling_delay(cap_deadline(), Duration::from_secs(121))?;
                if deadline > Instant::now() {
                    std::fs::write(&release.0, b"ready").map_err(|_| BlameUnavailable::Failed)?;
                }
                Ok(deadline)
            });
        assert_eq!(
            delayed_over.unwrap_err(),
            BlameUnavailable::Overflow,
            "combined cap after 121 seconds of modeled scheduling delay"
        );

        // A real non-outputting child also retains its named timeout; an
        // already-expired injected deadline needs no permanent fixture sleep.
        let stalled = run_bounded(&mut sh("exec sleep 300"), BLAME_OUTPUT_CAP, Instant::now());
        assert_eq!(
            stalled.unwrap_err(),
            BlameUnavailable::Timeout,
            "a stalled child must retain its named Timeout diagnostic"
        );
        let ok = run_bounded(
            &mut sh("head -c 65536 /dev/zero"),
            BLAME_OUTPUT_CAP,
            cap_deadline(),
        )
        .unwrap();
        assert_eq!(ok.stdout.len(), 65_536);
        assert!(ok.success);
        let over = run_bounded(
            &mut sh("head -c 65537 /dev/zero"),
            BLAME_OUTPUT_CAP,
            cap_deadline(),
        );
        assert_eq!(over.unwrap_err(), BlameUnavailable::Overflow);
        let split_ok = run_bounded(
            &mut sh("head -c 32768 /dev/zero; head -c 32768 /dev/zero >&2"),
            BLAME_OUTPUT_CAP,
            cap_deadline(),
        )
        .unwrap();
        assert_eq!(
            (split_ok.stdout.len(), split_ok.stderr.len()),
            (32_768, 32_768)
        );
        let split_over = run_bounded(
            &mut sh("head -c 32768 /dev/zero; head -c 32769 /dev/zero >&2"),
            BLAME_OUTPUT_CAP,
            cap_deadline(),
        );
        assert_eq!(split_over.unwrap_err(), BlameUnavailable::Overflow);
        // Scenario: cap enforced under a slow host [FB1-01]
        // Given an injected delay of 2 s per read in the fixture child, the result is Overflow, not Timeout.
        let slow_over = run_bounded(
            &mut sh(
                "sleep 2; head -c 32768 /dev/zero; sleep 2; head -c 32768 /dev/zero >&2; sleep 2; head -c 1 /dev/zero",
            ),
            BLAME_OUTPUT_CAP,
            cap_deadline(),
        );
        assert_eq!(slow_over.unwrap_err(), BlameUnavailable::Overflow);
        let endless = run_bounded(&mut sh("exec yes"), BLAME_OUTPUT_CAP, cap_deadline());
        assert_eq!(endless.unwrap_err(), BlameUnavailable::Overflow);
    }

    // traceability: untraced - R935-GIT2-06 a stalled child is stopped at the deadline and reaped
    // mutant: skip the kill or the wait on timeout
    #[cfg(unix)]
    #[test]
    fn bounded_runner_times_out_and_reaps_only_its_child() {
        let dir =
            crate::test_tmp::temp_dir().join(format!("editxr-blame-reap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");
        // Deterministically delay readiness past the old deadline, then arm the timeout only
        // after the child has published its pid file.
        let script = format!(
            "sleep 0.5; echo $$ > '{}'; exec sleep 300",
            pid_file.display()
        );
        let started = Instant::now();
        let mut pid = None;
        let mut ready_at = None;
        let mut readiness_failure = None;
        let res = run_bounded_with_deadline(&mut sh(&script), BLAME_OUTPUT_CAP, || {
            let ceiling = Instant::now() + Duration::from_secs(30);
            loop {
                match std::fs::read_to_string(&pid_file) {
                    Ok(contents) if !contents.trim().is_empty() => {
                        pid = Some(contents.trim().to_owned());
                        ready_at = Some(Instant::now());
                        return Ok(soon(300));
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        readiness_failure = Some(format!(
                            "pid file {} could not be read before the 30s ceiling: {error}",
                            pid_file.display()
                        ));
                        return Err(BlameUnavailable::Failed);
                    }
                }
                if Instant::now() >= ceiling {
                    readiness_failure = Some(format!(
                        "pid file {} was not written before the 30s ceiling",
                        pid_file.display()
                    ));
                    return Err(BlameUnavailable::Failed);
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        assert_eq!(
            res.unwrap_err(),
            BlameUnavailable::Timeout,
            "{}",
            readiness_failure.unwrap_or_else(|| "pid file readiness succeeded".to_owned())
        );
        assert!(ready_at.unwrap().elapsed() >= Duration::from_millis(250));
        assert!(started.elapsed() < Duration::from_secs(120));
        let pid = pid.unwrap();
        let probe = Command::new("kill").args(["-0", &pid]).output().unwrap();
        assert!(
            !probe.status.success(),
            "child {pid} must be gone after reaping"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - FLAKEBLAME1-04 a missing pid file names its path and reaps the child
    // mutant: return a bare NotFound or skip child cleanup when readiness reaches its ceiling
    #[cfg(unix)]
    #[test]
    fn bounded_runner_names_and_reaps_child_when_pid_file_never_appears() {
        let dir = crate::test_tmp::temp_dir()
            .join(format!("editxr-blame-reap-never-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");
        let pid_observer = dir.join("child-id");
        let script = format!("echo $$ > '{}'; exec sleep 300", pid_observer.display());
        let started = Instant::now();
        let mut readiness_failure = None;
        let result = run_bounded_with_deadline(&mut sh(&script), BLAME_OUTPUT_CAP, || {
            let ceiling = Instant::now() + Duration::from_secs(30);
            loop {
                match std::fs::read_to_string(&pid_file) {
                    Ok(contents) if !contents.trim().is_empty() => {
                        return Ok(soon(300));
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        readiness_failure = Some(format!(
                            "pid file {} could not be read before the 30s ceiling: {error}",
                            pid_file.display()
                        ));
                        return Err(BlameUnavailable::Failed);
                    }
                }
                if Instant::now() >= ceiling {
                    readiness_failure = Some(format!(
                        "pid file {} was not written before the 30s ceiling",
                        pid_file.display()
                    ));
                    return Err(BlameUnavailable::Failed);
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        assert_eq!(result.unwrap_err(), BlameUnavailable::Failed);
        let diagnostic = readiness_failure.expect("ceiling failure names the missing pid file");
        assert!(
            diagnostic.contains(&pid_file.display().to_string()),
            "ceiling diagnostic must name pid file {}: {diagnostic}",
            pid_file.display()
        );
        assert!(diagnostic.contains("30s ceiling"), "{diagnostic}");
        assert!(started.elapsed() < Duration::from_secs(120));

        // This separate observation path lets the test prove cleanup without publishing the
        // pid file whose absence is under test.
        let pid = std::fs::read_to_string(&pid_observer)
            .expect("child wrote its observation pid")
            .trim()
            .to_owned();
        let probe = Command::new("kill").args(["-0", &pid]).output().unwrap();
        if probe.status.success() {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
        }
        assert!(
            !probe.status.success(),
            "child {pid} must be gone after pid-file readiness fails"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - #662 A4b blame include refusal
    // mutant: skip the include probe, or run the blame probe with --includes again.
    #[cfg(unix)]
    #[test]
    fn a4b_02_blame_refuses_a_repository_with_includes() {
        let dir =
            crate::test_tmp::temp_dir().join(format!("editxr-a4b-blame-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .current_dir(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .status()
                .unwrap()
                .success());
        };
        git(&["init", "-b", "main"]);
        std::fs::write(dir.join("a.md"), "one\n").unwrap();
        git(&["add", "a.md"]);
        git(&["commit", "-m", "c"]);
        let oid = String::from_utf8(
            Command::new("git")
                .current_dir(&dir)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();
        let request = BlameRequest {
            worktree_root: dir.canonicalize().unwrap(),
            relative_path: "a.md".into(),
            head_oid: oid,
            line: 1,
        };
        let provider = LocalGitBlameProvider::default();
        assert!(provider.blame_line(&request).is_ok());
        let config = dir.join(".git/config");
        let original = std::fs::read_to_string(&config).unwrap();
        let extra = dir.join("extra.cfg");
        std::fs::write(&extra, "[user]\n\tname = x\n").unwrap();
        std::fs::write(
            &config,
            format!("{original}[include]\n\tpath = {}\n", extra.display()),
        )
        .unwrap();
        assert_eq!(
            provider.blame_line(&request).unwrap_err(),
            BlameUnavailable::BoundaryUnenforceable
        );
        // An included textconv name must not slip past either: the include itself is refused.
        std::fs::write(&extra, "[diff \"x\"]\n\ttextconv = true\n").unwrap();
        assert_eq!(
            provider.blame_line(&request).unwrap_err(),
            BlameUnavailable::BoundaryUnenforceable
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - #662 residual R3 (review BB12D60E R1)
    // mutant: join the drain threads without a deadline after the child exits.
    #[cfg(unix)]
    #[test]
    fn a4b_05_orphan_holding_the_pipes_cannot_defeat_the_deadline() {
        let started = Instant::now();
        let res = run_bounded(&mut sh("sleep 300 & exit 0"), BLAME_OUTPUT_CAP, soon(500));
        assert_eq!(res.unwrap_err(), BlameUnavailable::Timeout);
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "{:?}",
            started.elapsed()
        );
    }

    // traceability: untraced - R935-GIT2-06 a missing executable is a plain failure, not a panic
    #[cfg(unix)]
    #[test]
    fn bounded_runner_reports_spawn_failure() {
        // Fixture completion is not the production BLAME_DEADLINE contract.
        const FIXTURE_COMPLETION_BUDGET: Duration = Duration::from_secs(120);
        let fixture_deadline = || Instant::now() + FIXTURE_COMPLETION_BUDGET;
        let mut cmd = Command::new("/nonexistent/editxr-no-such-binary");
        assert_eq!(
            run_bounded(&mut cmd, 10, fixture_deadline()).unwrap_err(),
            BlameUnavailable::Failed
        );
        assert!(
            !run_bounded(&mut sh("sleep 2; exit 3"), 10, fixture_deadline())
                .expect("delayed exit3 fixture must complete within its finite 120s ceiling")
                .success
        );
        assert!(
            run_bounded(&mut sh("exit 0"), 10, fixture_deadline())
                .expect("successful fixture must complete within its finite 120s ceiling")
                .success,
            "a genuine successful exit is distinct from exit3"
        );

        // Start the expiry only after this owned child identifies itself. This
        // proves the real timeout/reap path without using scheduler latency as
        // a correctness assertion or waiting 120 seconds for a stalled child.
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = crate::test_tmp::temp_dir().join(format!(
            "editxr-blamespawn-stall-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let pid_file = dir.join("owned-child.pid");
        let mut stall = sh("printf '%s\n' \"$$\" > \"$FBSP1_PID_FILE\"; exec /bin/sleep 300");
        stall.env("FBSP1_PID_FILE", &pid_file);
        let mut observed_pid = None;
        let stalled = run_bounded_with_deadline(&mut stall, 10, || {
            let readiness_ceiling = fixture_deadline();
            loop {
                match std::fs::read_to_string(&pid_file) {
                    Ok(text) if text.trim().parse::<u32>().is_ok() => {
                        observed_pid = Some(text.trim().to_owned());
                        return Ok(Instant::now());
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err(BlameUnavailable::Failed),
                }
                if Instant::now() >= readiness_ceiling {
                    return Err(BlameUnavailable::Failed);
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        assert_eq!(
            stalled.unwrap_err(),
            BlameUnavailable::Timeout,
            "owned stalled fixture must expire at its finite post-readiness deadline"
        );
        let pid = observed_pid.expect("owned stalled child must acknowledge readiness");
        let probe = Command::new("kill").args(["-0", &pid]).output().unwrap();
        assert!(
            !probe.status.success(),
            "owned stalled child {pid} must be reaped before the timeout is returned"
        );
    }
}
