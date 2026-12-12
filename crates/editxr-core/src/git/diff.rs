//! Gutter diff decoration provider (spec §18, Wave 5; R935 `#662`).
//!
//! Computes line-by-line diff markers and bounded read-only unified diff lines
//! comparing an active document buffer against a committed `HEAD` baseline
//! without blocking editing.

/// Maximum lines per side for LCS gutter/unified diff alignment (`R935-GIT-06`).
pub const MAX_DIFF_LINES_PER_SIDE: usize = 2_000;

/// Maximum LCS matrix cells (`2_000 * 2_000`) before refusing allocation (`R935-GIT-06`).
pub const MAX_DIFF_LCS_CELLS: usize = MAX_DIFF_LINES_PER_SIDE * MAX_DIFF_LINES_PER_SIDE;

/// Returned when either diff side exceeds [`MAX_DIFF_LINES_PER_SIDE`] or [`MAX_DIFF_LCS_CELLS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffLimitExceeded {
    /// Number of lines in the baseline (`HEAD`) input.
    pub base_lines: usize,
    /// Number of lines in the active buffer input.
    pub current_lines: usize,
}

/// Checks whether `(base_len, curr_len)` fits within [`MAX_DIFF_LINES_PER_SIDE`] and [`MAX_DIFF_LCS_CELLS`].
#[must_use]
pub const fn within_diff_bounds(base_len: usize, curr_len: usize) -> bool {
    base_len <= MAX_DIFF_LINES_PER_SIDE
        && curr_len <= MAX_DIFF_LINES_PER_SIDE
        && base_len.saturating_mul(curr_len) <= MAX_DIFF_LCS_CELLS
}

/// Diff status of a single line in the active document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineDiffState {
    /// Line is identical to base.
    Unchanged,
    /// Line was added in the active buffer.
    Added,
    /// Line was modified in the active buffer.
    Modified,
    /// One or more lines were deleted immediately preceding this line.
    DeletedAbove,
}

/// Gutter decoration marker for a single line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GutterDiffMarker {
    /// 1-indexed line number in the active document.
    pub line_number: usize,
    /// Diff state for this line.
    pub state: LineDiffState,
}

impl GutterDiffMarker {
    /// Returns the single-character glyph representing this diff marker.
    #[must_use]
    pub fn glyph(&self) -> &'static str {
        match self.state {
            LineDiffState::Unchanged => " ",
            LineDiffState::Added => "+",
            LineDiffState::Modified => "~",
            LineDiffState::DeletedAbove => "_",
        }
    }
}

/// Checked gutter diff alignment that refuses allocation when either side exceeds [`MAX_DIFF_LINES_PER_SIDE`].
///
/// # Errors
/// Returns [`DiffLimitExceeded`] without allocating the LCS table when bounds are exceeded.
pub fn compute_gutter_diff_checked(
    base_lines: &[&str],
    current_lines: &[&str],
) -> Result<Vec<GutterDiffMarker>, DiffLimitExceeded> {
    let base_len = base_lines.len();
    let curr_len = current_lines.len();
    if !within_diff_bounds(base_len, curr_len) {
        return Err(DiffLimitExceeded {
            base_lines: base_len,
            current_lines: curr_len,
        });
    }
    if curr_len == 0 {
        return Ok(Vec::new());
    }
    if base_len == 0 {
        return Ok((1..=curr_len)
            .map(|i| GutterDiffMarker {
                line_number: i,
                state: LineDiffState::Added,
            })
            .collect());
    }

    // Dynamic programming LCS table (bounded by MAX_DIFF_LCS_CELLS = 4_000_000)
    let mut dp = vec![vec![0u32; curr_len + 1]; base_len + 1];
    for i in 0..base_len {
        for j in 0..curr_len {
            if base_lines[i] == current_lines[j] {
                dp[i + 1][j + 1] = dp[i][j] + 1;
            } else {
                dp[i + 1][j + 1] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    // Backtrack to extract edit script
    let mut i = base_len;
    let mut j = curr_len;
    let mut curr_states = vec![LineDiffState::Unchanged; curr_len];
    let mut deleted_above = vec![0usize; curr_len];
    let mut deleted_at_eof = 0usize;

    while i > 0 || j > 0 {
        if i > 0 && j > 0 && base_lines[i - 1] == current_lines[j - 1] {
            i -= 1;
            j -= 1;
        } else if j > 0 && (i == 0 || dp[i][j - 1] >= dp[i - 1][j]) {
            curr_states[j - 1] = LineDiffState::Added;
            j -= 1;
        } else if i > 0 {
            if j < curr_len {
                deleted_above[j] += 1;
            } else {
                deleted_at_eof += 1;
            }
            i -= 1;
        }
    }

    // Combine insertions and deletions across contiguous replacement hunks
    let mut idx = 0;
    while idx < curr_len {
        if curr_states[idx] == LineDiffState::Added {
            let mut rem_del = deleted_above[idx];
            let mut k = idx;
            while k < curr_len && curr_states[k] == LineDiffState::Added {
                if rem_del > 0 {
                    curr_states[k] = LineDiffState::Modified;
                    rem_del -= 1;
                }
                k += 1;
            }
            if rem_del > 0 && k < curr_len && curr_states[k] == LineDiffState::Unchanged {
                deleted_above[k] += rem_del;
            }
            idx = k;
        } else {
            if deleted_above[idx] > 0 && curr_states[idx] == LineDiffState::Unchanged {
                curr_states[idx] = LineDiffState::DeletedAbove;
            }
            idx += 1;
        }
    }
    if deleted_at_eof > 0 && curr_len > 0 && curr_states[curr_len - 1] == LineDiffState::Unchanged {
        curr_states[curr_len - 1] = LineDiffState::DeletedAbove;
    }

    let mut markers = Vec::with_capacity(curr_len);
    for (line_idx, &state) in curr_states.iter().enumerate() {
        markers.push(GutterDiffMarker {
            line_number: line_idx + 1,
            state,
        });
    }
    Ok(markers)
}

/// Computes gutter diff markers from line slices using LCS diff alignment.
///
/// Returns an empty `Vec` if either side exceeds [`MAX_DIFF_LINES_PER_SIDE`].
#[must_use]
pub fn compute_gutter_diff(base_lines: &[&str], current_lines: &[&str]) -> Vec<GutterDiffMarker> {
    compute_gutter_diff_checked(base_lines, current_lines).unwrap_or_default()
}

fn split_diff_lines(content: &str) -> Vec<&str> {
    if content.is_empty() {
        Vec::new()
    } else {
        content.lines().collect()
    }
}

/// Checked whole-string gutter diff alignment (`R935-GIT-06`).
///
/// # Errors
/// Returns [`DiffLimitExceeded`] without allocating the LCS table when bounds are exceeded.
pub fn parse_and_diff_checked(
    base_content: &str,
    current_content: &str,
) -> Result<Vec<GutterDiffMarker>, DiffLimitExceeded> {
    let base = split_diff_lines(base_content);
    let current = split_diff_lines(current_content);
    compute_gutter_diff_checked(&base, &current)
}

/// Convenience function to compute gutter diff markers from whole strings.
#[must_use]
pub fn parse_and_diff(base_content: &str, current_content: &str) -> Vec<GutterDiffMarker> {
    parse_and_diff_checked(base_content, current_content).unwrap_or_default()
}

const MAX_DIFF_DISPLAY_PATH_SCALARS: usize = 1_024;
const MAX_DIFF_SHORT_OID_SCALARS: usize = 8;

fn is_unsafe_metadata_scalar(ch: char) -> bool {
    matches!(
        ch,
        '\0'..='\x1f'
            | '\x7f'..='\u{009f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}

fn format_diff_display_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_DIFF_DISPLAY_PATH_SCALARS));
    let mut count = 0usize;
    for ch in raw.chars() {
        if is_unsafe_metadata_scalar(ch) {
            for escaped in ch.escape_default() {
                if count == MAX_DIFF_DISPLAY_PATH_SCALARS {
                    out.push('…');
                    return out;
                }
                out.push(escaped);
                count += 1;
            }
        } else {
            if count == MAX_DIFF_DISPLAY_PATH_SCALARS {
                out.push('…');
                return out;
            }
            out.push(ch);
            count += 1;
        }
    }
    out
}

fn format_diff_short_oid(head_oid: &str) -> String {
    let mut out = String::with_capacity(MAX_DIFF_SHORT_OID_SCALARS);
    for ch in head_oid.chars().take(MAX_DIFF_SHORT_OID_SCALARS) {
        if is_unsafe_metadata_scalar(ch) {
            out.extend(ch.escape_default());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Formats a bounded, read-only unified diff view comparing `current_content` against `base_content`.
#[must_use]
pub fn format_readonly_head_diff(
    display_path: &str,
    head_oid: &str,
    base_content: &str,
    current_content: &str,
) -> Vec<String> {
    const MAX_DIFF_SOURCE_BYTES_PER_SIDE: usize = 4_194_304;
    let source_bytes_exceeded = base_content.len() > MAX_DIFF_SOURCE_BYTES_PER_SIDE
        || current_content.len() > MAX_DIFF_SOURCE_BYTES_PER_SIDE;
    let escaped_path = format_diff_display_path(display_path);
    let short_oid = format_diff_short_oid(head_oid);
    let mut out = vec![
        format!("Read-only HEAD diff ({escaped_path} @ {short_oid}) — Up/Down scroll, Esc close"),
        format!("--- a/{escaped_path}"),
        format!("+++ b/{escaped_path}"),
    ];
    if source_bytes_exceeded {
        out.push(format!(
            "Diff omitted: source byte count ({} vs {}) exceeds {MAX_DIFF_SOURCE_BYTES_PER_SIDE}-byte per-side limit",
            base_content.len(),
            current_content.len()
        ));
        return out;
    }
    let base = split_diff_lines(base_content);
    let current = split_diff_lines(current_content);
    if !within_diff_bounds(base.len(), current.len()) {
        out.push(format!(
            "Diff omitted: line count ({} vs {}) exceeds {MAX_DIFF_LINES_PER_SIDE}-line limit ({MAX_DIFF_LCS_CELLS} LCS cells)",
            base.len(),
            current.len()
        ));
        return out;
    }
    if base_content == current_content {
        out.push("Lines: +0 -0".to_owned());
        out.push("No differences against HEAD (working buffer is clean)".to_owned());
        return out;
    }

    let base_len = base.len();
    let curr_len = current.len();
    let mut dp = vec![vec![0u32; curr_len + 1]; base_len + 1];
    for i in 0..base_len {
        for j in 0..curr_len {
            if base[i] == current[j] {
                dp[i + 1][j + 1] = dp[i][j] + 1;
            } else {
                dp[i + 1][j + 1] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    // Capped by MAX_DIFF_LINES_PER_SIDE check above before pushing hunk lines.
    let mut added = 0;
    let mut removed = 0;
    let mut ops = Vec::with_capacity(base_len + curr_len);
    let mut i = base_len;
    let mut j = curr_len;
    while i > 0 || j > 0 {
        if i > 0 && j > 0 && base[i - 1] == current[j - 1] {
            ops.push(format!(" {}", base[i - 1]));
            i -= 1;
            j -= 1;
        } else if j > 0 && (i == 0 || dp[i][j - 1] >= dp[i - 1][j]) {
            ops.push(format!("+{}", current[j - 1]));
            added += 1;
            j -= 1;
        } else if i > 0 {
            ops.push(format!("-{}", base[i - 1]));
            removed += 1;
            i -= 1;
        }
    }
    ops.reverse();
    // Count LCS operations, independently of headers or source-text prefixes.
    out.push(format!("Lines: +{added} -{removed}"));
    if base == current {
        out.push(
            "Line endings or final newline differ; logical line text is unchanged.".to_owned(),
        );
    }
    out.push(format!("@@ -1,{base_len} +1,{curr_len} @@"));
    out.extend(ops);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: untraced - PV-GITSUM-01/03 postv1 #662 is outside the v1 feature manifest
    #[test]
    fn pv_gitsum_counts_source_operations_and_preserves_logical_lines() {
        let cases = [
            ("insertion", "", "one\n", "Lines: +1 -0"),
            ("deletion", "one\n", "", "Lines: +0 -1"),
            ("replacement", "old\n", "new\n", "Lines: +1 -1"),
            ("empty", "", "", "Lines: +0 -0"),
            ("clean", "same\n", "same\n", "Lines: +0 -0"),
            ("terminal newline", "same", "same\n", "Lines: +0 -0"),
            ("remove blank", "\n", "", "Lines: +0 -1"),
            ("add blank", "a\n", "a\n\n", "Lines: +1 -0"),
            (
                "duplicate alignment",
                "keep\nrepeat\nrepeat\n",
                "repeat\nkeep\nrepeat\n",
                "Lines: +1 -1",
            ),
            (
                "header-like source and unchanged prefixes",
                "--- real\n+++ real\n@@ real\n+keep\n-keep\nold\n",
                "--- real\n+++ real\n@@ real\n+keep\n-keep\nnew\nextra\n",
                "Lines: +2 -1",
            ),
        ];
        for (name, base, current, expected) in cases {
            let lines =
                format_readonly_head_diff("+++ source.md", "123456789abcdef", base, current);
            let summaries: Vec<_> = lines
                .iter()
                .filter(|line| line.starts_with("Lines: "))
                .collect();
            assert_eq!(summaries, vec![expected], "{name}: {lines:?}");
            assert_eq!(lines[1], "--- a/+++ source.md");
            assert_eq!(lines[2], "+++ b/+++ source.md");
            assert_eq!(
                lines
                    .iter()
                    .any(|line| line.contains("working buffer is clean")),
                base == current,
                "{name} must retain the existing byte-equality clean notice",
            );
        }
    }

    // traceability: untraced - PV-GITSUM-01/02 postv1 #662 exact bounded LCS summary, outside v1 manifest
    #[test]
    fn pv_gitsum_exact_limit_counts_operations_without_changing_gutter() {
        let base = "same\n".repeat(MAX_DIFF_LINES_PER_SIDE);
        let current = format!(
            "{}different\n",
            "same\n".repeat(MAX_DIFF_LINES_PER_SIDE - 1)
        );
        let markers_before = parse_and_diff_checked(&base, &current).unwrap();
        let lines = format_readonly_head_diff("limit.md", "123456789", &base, &current);
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("Lines: "))
                .collect::<Vec<_>>(),
            vec!["Lines: +1 -1"]
        );
        assert!(lines.iter().any(|line| line == "@@ -1,2000 +1,2000 @@"));
        assert_eq!(
            parse_and_diff_checked(&base, &current).unwrap(),
            markers_before
        );
        assert!(lines.len() <= 2 * MAX_DIFF_LINES_PER_SIDE + 5);
    }

    // traceability: untraced - PV-GITSUM-02 postv1 #662 omitted work must not report zero, outside v1 manifest
    #[test]
    fn pv_gitsum_over_limit_never_claims_a_numeric_summary_or_clean_buffer() {
        let large = "same\n".repeat(MAX_DIFF_LINES_PER_SIDE + 1);
        for (base, current) in [(&large[..], ""), ("", &large[..]), (&large[..], &large[..])] {
            let lines = format_readonly_head_diff("limit.md", "123456789", base, current);
            assert!(lines.iter().any(|line| line.starts_with("Diff omitted:")));
            assert!(
                !lines.iter().any(|line| line.starts_with("Lines: ")),
                "{lines:?}"
            );
            assert!(!lines
                .iter()
                .any(|line| line.contains("working buffer is clean")));
            assert_eq!(lines.len(), 4);
        }
    }

    // traceability: untraced - git gutter diff identical lines unit test (Wave 5)
    #[test]
    fn test_identical_lines_are_unchanged() {
        let base = "line 1\nline 2\nline 3";
        let curr = "line 1\nline 2\nline 3";
        let markers = parse_and_diff(base, curr);
        assert_eq!(markers.len(), 3);
        for m in markers {
            assert_eq!(m.state, LineDiffState::Unchanged);
            assert_eq!(m.glyph(), " ");
        }
    }

    // traceability: untraced - git gutter diff all added unit test (Wave 5)
    #[test]
    fn test_all_added_when_base_empty() {
        let base = "";
        let curr = "alpha\nbeta";
        let markers = parse_and_diff(base, curr);
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0].state, LineDiffState::Added);
        assert_eq!(markers[0].glyph(), "+");
        assert_eq!(markers[1].state, LineDiffState::Added);
        assert_eq!(markers[1].glyph(), "+");
    }

    // traceability: untraced - git gutter diff line modified unit test (Wave 5)
    #[test]
    fn test_single_line_modified() {
        let base = "line 1\nold line\nline 3";
        let curr = "line 1\nnew line\nline 3";
        let markers = parse_and_diff(base, curr);
        assert_eq!(markers.len(), 3);
        assert_eq!(markers[0].state, LineDiffState::Unchanged);
        assert_eq!(markers[1].state, LineDiffState::Modified);
        assert_eq!(markers[1].glyph(), "~");
        assert_eq!(markers[2].state, LineDiffState::Unchanged);
    }

    // traceability: untraced - git gutter diff deleted line unit test (Wave 5)
    #[test]
    fn test_line_deleted_above() {
        let base = "line 1\ndeleted line\nline 3";
        let curr = "line 1\nline 3";
        let markers = parse_and_diff(base, curr);
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0].state, LineDiffState::Unchanged);
        assert_eq!(markers[1].state, LineDiffState::DeletedAbove);
        assert_eq!(markers[1].glyph(), "_");
    }

    // traceability: untraced - R935-GIT-02, R935-GIT-06 deletion boundary + modification + addition and 2000-line cap
    #[test]
    fn red_green_gutter_diff_preserves_deletion_boundary_and_enforces_2000_line_cap() {
        let markers = parse_and_diff("alpha\nbeta\ngamma\n", "beta2\ngamma\ndelta\n");
        assert_eq!(
            markers,
            vec![
                GutterDiffMarker {
                    line_number: 1,
                    state: LineDiffState::Modified,
                },
                GutterDiffMarker {
                    line_number: 2,
                    state: LineDiffState::DeletedAbove,
                },
                GutterDiffMarker {
                    line_number: 3,
                    state: LineDiffState::Added,
                },
            ]
        );
        let at_cap: Vec<&str> = vec!["x"; MAX_DIFF_LINES_PER_SIDE];
        assert!(compute_gutter_diff_checked(&at_cap, &at_cap).is_ok());
        let over_cap: Vec<&str> = vec!["x"; MAX_DIFF_LINES_PER_SIDE + 1];
        assert_eq!(
            compute_gutter_diff_checked(&over_cap, &at_cap),
            Err(DiffLimitExceeded {
                base_lines: MAX_DIFF_LINES_PER_SIDE + 1,
                current_lines: MAX_DIFF_LINES_PER_SIDE,
            })
        );
        assert!(compute_gutter_diff(&over_cap, &at_cap).is_empty());
    }
}
