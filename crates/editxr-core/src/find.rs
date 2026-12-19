//! F-036 Find: which key opens it, what each key means once it is open, and how
//! a query moves the cursor onto a match.
//!
//! The search engine itself already existed and is not duplicated here:
//! [`crate::find_replace::SearchMatch`] and
//! [`crate::find_replace::find_canonical_matches`] already find every literal
//! occurrence of a needle in the canonical rope. `spec/traceability/features.yaml`
//! records F-036 as `reach: 'no'` with the note "every entry point is
//! caller-less": `find_replace.rs`'s functions are called only from
//! `crates/editxr-core/tests/find_replace_tests.rs`, never from production code.
//! The engine is correct and tested, and no key reaches it. What was missing was
//! smaller: the interaction layer on top of it — the key that opens the prompt,
//! what typing and backspace do to the query, and how "next match" turns a list
//! of matches and a cursor position into a single target and a status line.
//!
//! # Why this is a module and not two `match` arms
//!
//! Same reason as [`crate::save_as`] and [`crate::history`]. The shipped editor
//! (`EditorApp`) does not call the reducer, so a key matched in one keymap is
//! absent from the other, and duplicating the arm lets the two keymaps drift
//! (issue #108 in the input layer). So the table lives here, in `editxr-core`,
//! rather than in the editor, and any caller asks it instead of re-deciding.
//!
//! **Today only one caller consults this table: the editor.** The reducer has
//! no find command at all — no `AppCommand` variant, no state field, and no
//! `reduce()` arm — so there is nothing here yet for it to call. Giving the
//! reducer a find command is a separate change. The table lives here anyway so
//! that when it gets one, the keymap still has a single home instead of a
//! second copy to keep in sync.
//!
//! # The key is the spec's
//!
//! `docs/design/editxr-e2e-architecture-spec-v3.0-zero-known-ambiguity.md`
//! line 7624 fixes it: "Default keys: ...; **Ctrl+F Find**; Ctrl+H Replace;
//! Ctrl+G Go To; ...". Line 7635 says v1 includes literal and regex Find with
//! next/previous, and line 7636 says search operates on the canonical Markdown
//! source. This module only wires the key and the next-match/status decisions;
//! regex, Replace, and Go To are not implemented here.

use crate::find_replace::SearchMatch;
use editxr_document::DocumentRope;

/// What a key asks of Find when no prompt is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindIntent {
    /// Open the query prompt.
    Open,
}

/// Maps a key to a Find intent, or `None` when it is not the Find key.
#[must_use]
pub fn find_intent_for_key(key: &str) -> Option<FindIntent> {
    match key {
        "ctrl+f" => Some(FindIntent::Open),
        _ => None,
    }
}

/// One step of the Find prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindStep {
    /// Accept the query as typed and jump to the next match.
    Confirm,
    /// Accept the query as typed and jump to the previous match.
    Previous,
    /// Abandon Find. The cursor does not move.
    Cancel,
    /// Replace the typed query with this text.
    Edit(String),
    /// The key means nothing here; hold the prompt and do nothing.
    Ignore,
}

/// Most UTF-8 bytes a Find query may hold (R935).
pub const MAX_FIND_QUERY_BYTES: usize = 256;

/// True when every scalar in the grapheme cluster is Unicode whitespace.
fn cluster_is_whitespace(cluster: &str) -> bool {
    !cluster.is_empty() && cluster.chars().all(char::is_whitespace)
}

/// Remove trailing whitespace grapheme clusters, then the preceding maximal
/// run of non-whitespace grapheme clusters. Retains every earlier byte exactly
/// and never splits a cluster (FQW-01 / FQW-02).
fn delete_trailing_query_word(typed: &str) -> String {
    let clusters: Vec<(usize, &str)> = crate::markdown_projection::display_clusters(typed)
        .map(|(start, cluster, _)| (start, cluster))
        .collect();
    if clusters.is_empty() {
        return String::new();
    }
    let mut keep = clusters.len();
    while keep > 0 && cluster_is_whitespace(clusters[keep - 1].1) {
        keep -= 1;
    }
    while keep > 0 && !cluster_is_whitespace(clusters[keep - 1].1) {
        keep -= 1;
    }
    if keep == 0 {
        String::new()
    } else {
        typed[..clusters[keep].0].to_owned()
    }
}

/// One step of the open prompt, as a pure function of the key and what has
/// been typed so far.
///
/// Same rules as [`crate::save_as::prompt_step_for_key`]: a single printable,
/// non-control character extends the query; anything longer is a named key
/// (arrows, function keys, chords) and must never be typed into the query —
/// that is how a modal silently eats navigation.
#[must_use]
pub fn prompt_step_for_key(key: &str, typed: &str) -> FindStep {
    match key {
        "esc" => FindStep::Cancel,
        "enter" | "down" => FindStep::Confirm,
        "up" | "shift+enter" => FindStep::Previous,
        "backspace" => {
            let mut next = typed.to_owned();
            next.truncate(crate::markdown_projection::prev_cluster_boundary(
                typed,
                typed.len(),
            ));
            FindStep::Edit(next)
        }
        "ctrl+u" => FindStep::Edit(String::new()),
        "ctrl+w" => FindStep::Edit(delete_trailing_query_word(typed)),
        // The Space key is named `space`, which is five characters long, so
        // the one-character arm below turned it away (EX-253 F2d/F2e).
        "space" if typed.len() < MAX_FIND_QUERY_BYTES => FindStep::Edit(format!("{typed} ")),
        other
            if other.chars().count() == 1
                && !other.chars().any(char::is_control)
                && typed.len() + other.len() <= MAX_FIND_QUERY_BYTES =>
        {
            FindStep::Edit(format!("{typed}{other}"))
        }
        _ => FindStep::Ignore,
    }
}

/// The match a "next" navigation lands on, and how it got there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindTarget {
    /// Start byte offset of the chosen match in the canonical rope.
    pub byte_start: usize,
    /// 1-based position of the chosen match among all matches.
    pub ordinal: usize,
    /// Total number of matches (the cap when `total_capped`).
    pub total: usize,
    /// True when more matches existed than the search returned.
    pub total_capped: bool,
    /// True when reaching this match required passing the end of the document.
    pub wrapped: bool,
}

/// Chooses the next match after `cursor_byte`, wrapping to the top when none
/// remains.
///
/// The first match whose `byte_start` is strictly greater than `cursor_byte`
/// wins, so a match starting exactly at the cursor is skipped rather than
/// re-selected: repeating "next" must move, never stall in place. If no match
/// qualifies and the list is non-empty, the first match in the document is
/// returned with `wrapped: true`. An empty list yields `None`.
#[must_use]
pub fn next_match_after(matches: &[SearchMatch], cursor_byte: usize) -> Option<FindTarget> {
    next_match_after_capped(matches, cursor_byte, false)
}

/// Like [`next_match_after`], carrying whether `matches` was truncated by the cap.
#[must_use]
pub fn next_match_after_capped(
    matches: &[SearchMatch],
    cursor_byte: usize,
    total_capped: bool,
) -> Option<FindTarget> {
    if matches.is_empty() {
        return None;
    }
    let total = matches.len();
    let past_cursor = matches
        .iter()
        .enumerate()
        .find(|(_, m)| m.byte_start > cursor_byte);
    if let Some((idx, m)) = past_cursor {
        return Some(FindTarget {
            byte_start: m.byte_start,
            ordinal: idx + 1,
            total,
            total_capped,
            wrapped: false,
        });
    }
    Some(FindTarget {
        byte_start: matches[0].byte_start,
        ordinal: 1,
        total,
        total_capped,
        wrapped: true,
    })
}

/// Chooses the last match whose `byte_start` is strictly less than `cursor_byte`,
/// wrapping to the bottom (the last match in the document) when none precedes it.
///
/// A match starting exactly at the caret is skipped so repeating "previous" always
/// moves backward. An empty list yields `None`.
#[must_use]
pub fn previous_match_before_capped(
    matches: &[SearchMatch],
    cursor_byte: usize,
    total_capped: bool,
) -> Option<FindTarget> {
    if matches.is_empty() {
        return None;
    }
    let total = matches.len();
    let before_cursor = matches
        .iter()
        .enumerate()
        .rev()
        .find(|(_, m)| m.byte_start < cursor_byte);
    if let Some((idx, m)) = before_cursor {
        return Some(FindTarget {
            byte_start: m.byte_start,
            ordinal: idx + 1,
            total,
            total_capped,
            wrapped: false,
        });
    }
    Some(FindTarget {
        byte_start: matches[total - 1].byte_start,
        ordinal: total,
        total,
        total_capped,
        wrapped: true,
    })
}

/// The row and byte-column of `byte` in `rope`.
///
/// Walks the rope's lines with [`DocumentRope::line_to_string`], accumulating
/// each line's byte length, which is the inverse of how the editor's own
/// `current_byte_offset` walks forward: that function sums `line.len()` for
/// every row before the cursor, so this function must agree with it. An
/// offset at or past the end of the document clamps to the last line and its
/// length rather than panicking or reporting a nonexistent row.
#[must_use]
pub fn row_col_for_byte(rope: &DocumentRope, byte: usize) -> (usize, usize) {
    let total_lines = rope.len_lines();
    if total_lines == 0 {
        return (0, 0);
    }
    let mut offset = 0usize;
    for row in 0..total_lines {
        let Some(line) = rope.line_to_string(row) else {
            break;
        };
        let line_len = line.len();
        let is_last = row + 1 == total_lines;
        if is_last || byte < offset + line_len {
            let col = byte.saturating_sub(offset).min(line_len);
            return (row, col);
        }
        offset += line_len;
    }
    (total_lines - 1, 0)
}

/// The status line for a "next match" outcome.
///
/// These exact strings are asserted by tests in another crate.
#[must_use]
pub fn outcome_notice(needle: &str, target: Option<&FindTarget>) -> String {
    match target {
        None => format!("No matches for \"{needle}\""),
        Some(t) => {
            let plus = if t.total_capped { "+" } else { "" };
            if t.wrapped {
                format!(
                    "Match {} of {}{plus} (wrapped to the top)",
                    t.ordinal, t.total
                )
            } else {
                format!("Match {} of {}{plus}", t.ordinal, t.total)
            }
        }
    }
}

/// The status line for a "previous match" outcome.
#[must_use]
pub fn previous_outcome_notice(needle: &str, target: Option<&FindTarget>) -> String {
    match target {
        None => format!("No matches for \"{needle}\""),
        Some(t) => {
            let plus = if t.total_capped { "+" } else { "" };
            if t.wrapped {
                format!(
                    "Match {} of {}{plus} (wrapped to the bottom)",
                    t.ordinal, t.total
                )
            } else {
                format!("Match {} of {}{plus}", t.ordinal, t.total)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use editxr_document::DocumentRope;

    // traceability: F-036 - the spec's Find key opens the prompt, and no other key does.
    #[test]
    fn only_the_spec_find_key_opens_the_prompt() {
        assert_eq!(find_intent_for_key("ctrl+f"), Some(FindIntent::Open));
        for other in ["ctrl+h", "ctrl+g", "f", "shift+f", "esc", ""] {
            assert_eq!(find_intent_for_key(other), None, "{other} must not open it");
        }
    }

    // traceability: F-036 - esc cancels and enter confirms, distinctly. A prompt where
    // both did the same thing would lose the query on a mistyped key.
    #[test]
    fn find_cancel_and_confirm_are_distinct() {
        assert_eq!(prompt_step_for_key("esc", "fox"), FindStep::Cancel);
        assert_eq!(prompt_step_for_key("enter", "fox"), FindStep::Confirm);
    }

    // traceability: F-036 - typing extends the query and backspace shortens it.
    #[test]
    fn typing_and_backspace_edit_the_query() {
        assert_eq!(
            prompt_step_for_key("x", "fo"),
            FindStep::Edit("fox".to_owned())
        );
        assert_eq!(prompt_step_for_key("f", ""), FindStep::Edit("f".to_owned()));
        assert_eq!(
            prompt_step_for_key("backspace", "fox"),
            FindStep::Edit("fo".to_owned())
        );
        // Backspace on an empty query is not an error and not a cancel.
        assert_eq!(
            prompt_step_for_key("backspace", ""),
            FindStep::Edit(String::new())
        );
    }

    // traceability: F-036-EVT-01 - the Space key (named `space`) and a plus both extend the query.
    #[test]
    fn space_and_plus_extend_the_query() {
        assert_eq!(
            prompt_step_for_key("space", "a"),
            FindStep::Edit("a ".to_owned())
        );
        assert_eq!(
            prompt_step_for_key("space", ""),
            FindStep::Edit(" ".to_owned())
        );
        assert_eq!(
            prompt_step_for_key("+", "a"),
            FindStep::Edit("a+".to_owned())
        );
    }

    // traceability: F-036 - a named key is never typed into the query. Without this a
    // modal swallows navigation and writes "up" into the search text.
    // mutant: prompt_step_for_key maps "up" to FindStep::Confirm or FindStep::Ignore instead of FindStep::Previous.
    #[test]
    fn named_keys_are_ignored_rather_than_typed_into_the_query() {
        assert_eq!(prompt_step_for_key("up", "fox"), FindStep::Previous);
        assert_eq!(prompt_step_for_key("down", "fox"), FindStep::Confirm);
        for key in ["left", "right", "pageup", "f1", "ctrl+f", "tab"] {
            assert_eq!(
                prompt_step_for_key(key, "fox"),
                FindStep::Ignore,
                "{key} must not become part of the query"
            );
        }
    }

    fn sample_matches() -> Vec<SearchMatch> {
        vec![
            SearchMatch {
                byte_start: 4,
                byte_end: 7,
                owning_construct: None,
            },
            SearchMatch {
                byte_start: 16,
                byte_end: 19,
                owning_construct: None,
            },
            SearchMatch {
                byte_start: 28,
                byte_end: 31,
                owning_construct: None,
            },
        ]
    }

    // traceability: F-036 - "next" lands on the first match strictly past the cursor,
    // skipping a match that starts exactly at the cursor so repeating "next" always
    // moves forward.
    #[test]
    fn next_match_after_returns_the_first_match_past_the_cursor() {
        let matches = sample_matches();
        let target = next_match_after(&matches, 10).expect("a match past 10");
        assert_eq!(target.byte_start, 16);
        assert_eq!(target.ordinal, 2);
        assert_eq!(target.total, 3);
        assert!(!target.wrapped);

        // A cursor sitting exactly on a match's start is not re-selected: the
        // next strictly-greater match wins instead.
        let at_start = next_match_after(&matches, 4).expect("a match past 4");
        assert_eq!(at_start.byte_start, 16);
        assert_eq!(at_start.ordinal, 2);
        assert!(!at_start.wrapped);
    }

    // traceability: F-036 - once the cursor is past every match, "next" wraps to the
    // first match in the document and says so.
    #[test]
    fn next_match_after_wraps_and_says_so() {
        let matches = sample_matches();
        let target = next_match_after(&matches, 100).expect("wraps to the first match");
        assert_eq!(target.byte_start, 4);
        assert_eq!(target.ordinal, 1);
        assert_eq!(target.total, 3);
        assert!(target.wrapped);
    }

    // traceability: F-036 - no matches means no target, never a false wrap.
    #[test]
    fn next_match_after_is_none_when_there_are_no_matches() {
        assert_eq!(next_match_after(&[], 0), None);
    }

    // traceability: F-036-UBI-01 - Find byte coordinates preserve UTF-8, CRLF and LF-only line semantics.
    // mutant: captured coordinates use scalar columns, one-byte CRLF accumulation or U+2028 line breaks.
    #[test]
    fn row_col_for_byte_maps_offsets_onto_lines() {
        fn validate_coordinates(actual: &[(usize, usize)], cases: &[(usize, (usize, usize))]) {
            let expected: Vec<_> = cases.iter().map(|(_, coordinate)| *coordinate).collect();
            assert_eq!(actual, expected.as_slice(), "literal row/byte-column table");
        }

        let rope = DocumentRope::from_bytes(b"abc\nde\nfghi").expect("valid utf8");
        let ascii_before = rope.to_bytes();
        // "abc\n" is 4 bytes (row 0), "de\n" is 3 bytes (row 1), "fghi" is row 2.
        assert_eq!(row_col_for_byte(&rope, 0), (0, 0));
        assert_eq!(row_col_for_byte(&rope, 3), (0, 3));
        assert_eq!(row_col_for_byte(&rope, 4), (1, 0));
        assert_eq!(row_col_for_byte(&rope, 6), (1, 2));
        assert_eq!(row_col_for_byte(&rope, 7), (2, 0));
        // Past the end of the document clamps to the last line and its length.
        assert_eq!(row_col_for_byte(&rope, 999), (2, 4));
        assert_eq!(rope.to_bytes(), ascii_before);

        let source = "é🙂\r\n界x\r\nz";
        let rope = DocumentRope::from_bytes(source.as_bytes()).expect("valid utf8");
        let before = rope.to_bytes();
        assert_eq!(before.len(), 15);
        assert_eq!(source[..6].chars().count(), 2);
        assert_ne!(source[..6].chars().count(), source[..6].len());
        let cases = [
            (0, (0, 0)),
            (2, (0, 2)),
            (6, (0, 6)),
            (7, (0, 7)),
            (8, (1, 0)),
            (11, (1, 3)),
            (12, (1, 4)),
            (13, (1, 5)),
            (14, (2, 0)),
            (15, (2, 1)),
            (16, (2, 1)),
            (usize::MAX, (2, 1)),
        ];
        let captured: Vec<_> = cases
            .iter()
            .map(|(offset, _)| {
                assert!(source.is_char_boundary((*offset).min(source.len())));
                row_col_for_byte(&rope, *offset)
            })
            .collect();
        validate_coordinates(&captured, &cases);
        assert_eq!(rope.to_bytes(), before);

        let separator_source = "a\u{2028}b\nz";
        let separator_rope =
            DocumentRope::from_bytes(separator_source.as_bytes()).expect("valid utf8");
        let separator_before = separator_rope.to_bytes();
        let separator_cases = [(4, (0, 4)), (6, (1, 0))];
        let separator_captured: Vec<_> = separator_cases
            .iter()
            .map(|(offset, _)| row_col_for_byte(&separator_rope, *offset))
            .collect();
        validate_coordinates(&separator_captured, &separator_cases);
        assert_eq!(separator_rope.to_bytes(), separator_before);

        // Corrupt captured results only; the literal oracle and production stay unchanged.
        let mut scalar_columns = captured.clone();
        scalar_columns[1] = (0, 1); // Byte 2 follows one scalar, not one byte.
        assert!(std::panic::catch_unwind(|| {
            validate_coordinates(&scalar_columns, &cases);
        })
        .is_err());

        let mut short_crlf = captured;
        short_crlf[4] = (1, 1); // One omitted CR byte before row 1.
        short_crlf[8] = (2, 2); // Two omitted CR bytes before row 2.
        assert!(std::panic::catch_unwind(|| {
            validate_coordinates(&short_crlf, &cases);
        })
        .is_err());

        let mut separator_as_newline = separator_captured;
        separator_as_newline[0] = (1, 0);
        separator_as_newline[1] = (2, 0);
        assert!(std::panic::catch_unwind(|| {
            validate_coordinates(&separator_as_newline, &separator_cases);
        })
        .is_err());
    }

    // traceability: F-036 - the status line distinguishes no match at all from a match
    // found only by wrapping, since the two mean different things to a user.
    #[test]
    fn outcome_notice_distinguishes_no_match_from_a_wrapped_match() {
        assert_eq!(outcome_notice("fox", None), "No matches for \"fox\"");
        let not_wrapped = FindTarget {
            byte_start: 16,
            ordinal: 2,
            total: 3,
            total_capped: false,
            wrapped: false,
        };
        assert_eq!(outcome_notice("fox", Some(&not_wrapped)), "Match 2 of 3");
        let wrapped = FindTarget {
            byte_start: 4,
            ordinal: 1,
            total: 3,
            total_capped: false,
            wrapped: true,
        };
        assert_eq!(
            outcome_notice("fox", Some(&wrapped)),
            "Match 1 of 3 (wrapped to the top)"
        );
    }

    // traceability: untraced - R1054-253-FPREV-01 R1054-253-FPREV-02 R1054-253-FPREV-03 post-v1 unmapped contract; protected manifest authority is separate.
    // mutant: previous_match_before_capped uses <= instead of < at the caret comparison, wraps to matches[0] instead of the last match, or computes ordinal off by one.
    #[test]
    fn previous_match_before_capped_returns_last_match_before_caret_and_wraps_to_bottom() {
        let matches = sample_matches();
        let target = previous_match_before_capped(&matches, 20, false).expect("a match before 20");
        assert_eq!(target.byte_start, 16);
        assert_eq!(target.ordinal, 2);
        assert_eq!(target.total, 3);
        assert!(!target.total_capped);
        assert!(!target.wrapped);

        // A caret sitting exactly on a match's start is skipped so repeating Up moves backward.
        let at_third =
            previous_match_before_capped(&matches, 28, false).expect("a match before 28");
        assert_eq!(at_third.byte_start, 16);
        assert_eq!(at_third.ordinal, 2);
        assert!(!at_third.wrapped);

        let at_second =
            previous_match_before_capped(&matches, 16, false).expect("a match before 16");
        assert_eq!(at_second.byte_start, 4);
        assert_eq!(at_second.ordinal, 1);
        assert!(!at_second.wrapped);

        // Caret at or before the first match wraps to the last match in the document.
        let wrapped_at_first =
            previous_match_before_capped(&matches, 4, false).expect("wraps to the last match");
        assert_eq!(wrapped_at_first.byte_start, 28);
        assert_eq!(wrapped_at_first.ordinal, 3);
        assert_eq!(wrapped_at_first.total, 3);
        assert!(!wrapped_at_first.total_capped);
        assert!(wrapped_at_first.wrapped);

        let wrapped_capped =
            previous_match_before_capped(&matches, 0, true).expect("wraps with cap flag");
        assert_eq!(wrapped_capped.byte_start, 28);
        assert_eq!(wrapped_capped.ordinal, 3);
        assert_eq!(wrapped_capped.total, 3);
        assert!(wrapped_capped.total_capped);
        assert!(wrapped_capped.wrapped);

        assert_eq!(previous_match_before_capped(&[], 10, false), None);
    }

    // traceability: untraced - R1054-253-FPREV-01 R1054-253-FPREV-02 R1054-253-FPREV-04 post-v1 unmapped contract; protected manifest authority is separate.
    // mutant: previous_outcome_notice formats wrapped targets with "wrapped to the top" or omits the "+" suffix when total_capped is true.
    #[test]
    fn previous_outcome_notice_formats_wrapped_to_bottom_and_capped_plus() {
        assert_eq!(
            previous_outcome_notice("fox", None),
            "No matches for \"fox\""
        );
        let not_wrapped = FindTarget {
            byte_start: 16,
            ordinal: 2,
            total: 3,
            total_capped: false,
            wrapped: false,
        };
        assert_eq!(
            previous_outcome_notice("fox", Some(&not_wrapped)),
            "Match 2 of 3"
        );
        let capped_unwrapped = FindTarget {
            total_capped: true,
            ..not_wrapped
        };
        assert_eq!(
            previous_outcome_notice("fox", Some(&capped_unwrapped)),
            "Match 2 of 3+"
        );
        let wrapped = FindTarget {
            byte_start: 28,
            ordinal: 3,
            total: 3,
            total_capped: false,
            wrapped: true,
        };
        assert_eq!(
            previous_outcome_notice("fox", Some(&wrapped)),
            "Match 3 of 3 (wrapped to the bottom)"
        );
        let capped_wrapped = FindTarget {
            total_capped: true,
            ..wrapped
        };
        assert_eq!(
            previous_outcome_notice("fox", Some(&capped_wrapped)),
            "Match 3 of 3+ (wrapped to the bottom)"
        );
        // outcome_notice and its strings are unchanged.
        assert_eq!(
            outcome_notice("fox", Some(&wrapped)),
            "Match 3 of 3 (wrapped to the top)"
        );
    }

    // mutant: ctrl+u removes only the last character (like backspace), returns Ignore, or ctrl+s also clears.
    // traceability: untraced - R1060-253-FCU-01/03 (#253) Ctrl+U replaces a typed Find query with the empty string while other chords stay ignored.
    #[test]
    fn r1060_253_fcu_01_ctrl_u_clears_a_typed_query_and_other_chords_stay_ignored() {
        assert_eq!(
            prompt_step_for_key("ctrl+u", "alpha beta"),
            FindStep::Edit(String::new())
        );
        assert_eq!(prompt_step_for_key("down", "alpha beta"), FindStep::Confirm);
        for chord in ["ctrl+s", "ctrl+q", "ctrl+f", "tab", "left"] {
            assert_eq!(
                prompt_step_for_key(chord, "alpha beta"),
                FindStep::Ignore,
                "{chord} must remain Ignore"
            );
        }
    }

    // mutant: ctrl+u on an empty query confirms, cancels, or returns Ignore instead of Edit(String::new()).
    // traceability: untraced - R1060-253-FCU-02 (#253) when the Find query is already empty, Ctrl+U returns an empty edit and does not confirm or cancel.
    #[test]
    fn r1060_253_fcu_02_ctrl_u_on_empty_query_returns_empty_edit() {
        let step = prompt_step_for_key("ctrl+u", "");
        assert_eq!(step, FindStep::Edit(String::new()));
        assert_ne!(step, FindStep::Confirm);
        assert_ne!(step, FindStep::Cancel);
    }
}
